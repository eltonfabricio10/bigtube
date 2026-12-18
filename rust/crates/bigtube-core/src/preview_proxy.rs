//! Local proxy that serves a googlevideo stream to GStreamer in bounded
//! ranges.
//!
//! Measured 2026-12-17 against a real video: googlevideo refuses open-ended
//! requests (`Range: bytes=0-`, or no Range at all) with HTTP 403, which is
//! exactly what GStreamer's `souphttpsrc` sends — so a direct URL never
//! plays, whatever headers ride along. Bounded ranges (`bytes=start-end`)
//! are served, including direct seeks, in chunks of at least 1 MiB.
//!
//! The proxy listens on `127.0.0.1` with an ephemeral port and a random
//! path token. GStreamer asks it for whatever range it wants; the proxy
//! translates that into sequential bounded chunks upstream and streams the
//! bytes back with correct `Content-Range`/`Content-Length`, so seeking in
//! the timeline keeps working. An upstream refusal is passed through as-is,
//! so the GUI still sees the 403 and can warn the user.
//!
//! GStreamer may open the same stream more than once (typefinding, then
//! decoding), and googlevideo refuses chunks requested in parallel or out
//! of order on one signed URL — measured 2026-12-17: the first preview
//! after opening the app died on the second audio chunk. So upstream
//! fetches are serialized through a shared chunk cache: each aligned
//! 1 MiB chunk is fetched at most once, in order, and repeated reads
//! (probes, seeks back) are served from memory. A refused chunk is
//! retried briefly before giving up, since the refusal is transient.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::player::StreamSource;

/// Upstream chunk size. 1 MiB bounded ranges were measured served at the
/// head, mid-file and on direct seeks; much larger single ranges were not.
const CHUNK: u64 = 1024 * 1024;
const MAX_REQUEST_HEAD: usize = 16 * 1024;
/// Cap on cached chunks per stream; beyond it the cache is dropped and
/// chunks are refetched on demand (a seek back still works, just slower).
const MAX_CACHE_BYTES: usize = 96 * 1024 * 1024;
/// Attempts per upstream chunk before a refusal is passed through.
const FETCH_ATTEMPTS: u32 = 3;

/// State shared by every connection to one proxy: the chunk cache plus the
/// stream metadata learned from the first upstream response. The mutex is
/// held across upstream fetches, which serializes them per stream.
#[derive(Default)]
struct ProxyState {
    total: Option<u64>,
    content_type: Option<String>,
    chunks: HashMap<u64, Arc<Vec<u8>>>,
    cached_bytes: usize,
}

/// A running proxy for one upstream stream. Dropping it stops the listener;
/// in-flight connections finish on their own (the pipeline is already gone
/// by then, so their writes fail fast).
pub struct PreviewProxy {
    local_url: String,
    shutdown: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
}

impl PreviewProxy {
    /// The `http://127.0.0.1:<port>/<token>` URL to hand to GStreamer.
    pub fn local_url(&self) -> &str {
        &self.local_url
    }
}

impl Drop for PreviewProxy {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Wake the accept loop so it notices the shutdown flag.
        if let Some(addr) = self
            .local_url
            .strip_prefix("http://")
            .and_then(|rest| rest.split('/').next())
        {
            let _ = TcpStream::connect(addr);
        }
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Whether `url` points at googlevideo, the only host that needs the proxy.
pub fn is_googlevideo_url(url: &str) -> bool {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    host == "googlevideo.com" || host.ends_with(".googlevideo.com")
}

/// Start a proxy for `source` if it is a googlevideo stream; `None` for
/// anything else (other sites and local files play directly).
pub fn proxy_googlevideo(source: &StreamSource) -> Option<PreviewProxy> {
    if !is_googlevideo_url(&source.url) {
        return None;
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = random_token();
    let local_url = format!("http://127.0.0.1:{port}/{token}");
    let shutdown = Arc::new(AtomicBool::new(false));
    let upstream = source.clone();
    let state = Arc::new(Mutex::new(ProxyState::default()));
    let thread_shutdown = shutdown.clone();
    let listener_thread = std::thread::spawn(move || {
        for connection in listener.incoming() {
            if thread_shutdown.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = connection else { continue };
            let upstream = upstream.clone();
            let state = state.clone();
            let token = token.clone();
            std::thread::spawn(move || handle_connection(stream, &upstream, &state, &token));
        }
    });
    Some(PreviewProxy {
        local_url,
        shutdown,
        listener_thread: Some(listener_thread),
    })
}

fn random_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mixed = nanos
        ^ (std::process::id() as u64).rotate_left(32)
        ^ COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::SeqCst);
    format!("{mixed:016x}")
}

struct ClientRequest {
    head_only: bool,
    path: String,
    range: Option<(u64, Option<u64>)>,
}

fn read_request(stream: &mut TcpStream) -> Option<ClientRequest> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") && buf.len() < MAX_REQUEST_HEAD {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => return None,
            Ok(_) => buf.push(byte[0]),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let mut lines = head.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?;
    let path = parts.next()?.to_string();
    let mut range = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("range") {
                range = parse_range(value.trim());
            }
        }
    }
    Some(ClientRequest {
        head_only: method.eq_ignore_ascii_case("HEAD"),
        path,
        range,
    })
}

/// Parse `bytes=start-end` / `bytes=start-`. Suffix ranges (`bytes=-N`) are
/// not something souphttpsrc sends; they fall back to a full read.
fn parse_range(value: &str) -> Option<(u64, Option<u64>)> {
    let spec = value.strip_prefix("bytes=")?.split(',').next()?;
    let (start, end) = spec.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end = if end.trim().is_empty() {
        None
    } else {
        Some(end.trim().parse().ok()?)
    };
    Some((start, end))
}

struct UpstreamChunk {
    status: u16,
    total: Option<u64>,
    content_type: Option<String>,
    body: Vec<u8>,
}

/// Fetch one bounded chunk, retrying transient refusals (403/429/5xx and
/// network errors) with a short backoff. A chunk that keeps refusing is
/// returned as-is so the caller can pass the status through.
fn fetch_chunk(source: &StreamSource, start: u64, end: u64) -> Option<UpstreamChunk> {
    let mut last = None;
    for attempt in 0..FETCH_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300 * u64::from(attempt)));
        }
        match fetch_chunk_once(source, start, end) {
            Some(chunk) if chunk.status == 206 => return Some(chunk),
            Some(chunk) if chunk.status == 403 || chunk.status == 429 || chunk.status >= 500 => {
                last = Some(chunk)
            }
            other => return other,
        }
    }
    last
}

fn fetch_chunk_once(source: &StreamSource, start: u64, end: u64) -> Option<UpstreamChunk> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .build();
    let mut request = agent
        .get(&source.url)
        .set("Range", &format!("bytes={start}-{end}"));
    for (name, value) in &source.headers {
        // The proxy owns Range; forwarding the client's copy (or a stale
        // Host) would break the bounded-range translation.
        if name.eq_ignore_ascii_case("range") || name.eq_ignore_ascii_case("host") {
            continue;
        }
        request = request.set(name, value);
    }
    match request.call() {
        Ok(response) => {
            let status = response.status();
            let total = response
                .header("Content-Range")
                .and_then(parse_content_range_total);
            let content_type = response.header("Content-Type").map(str::to_string);
            let mut body = Vec::new();
            let _ = response.into_reader().read_to_end(&mut body);
            Some(UpstreamChunk {
                status,
                total,
                content_type,
                body,
            })
        }
        Err(ureq::Error::Status(status, _)) => Some(UpstreamChunk {
            status,
            total: None,
            content_type: None,
            body: Vec::new(),
        }),
        Err(error) => {
            tracing::warn!("preview proxy upstream request failed: {error}");
            None
        }
    }
}

fn parse_content_range_total(value: &str) -> Option<u64> {
    value.rsplit('/').next()?.trim().parse().ok()
}

fn respond_status(stream: &mut TcpStream, status: u16) {
    let reason = match status {
        403 => "Forbidden",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        _ => "Upstream Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
}

fn handle_connection(
    mut stream: TcpStream,
    source: &StreamSource,
    state: &Mutex<ProxyState>,
    token: &str,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    if request.path.trim_start_matches('/') != token {
        respond_status(&mut stream, 404);
        return;
    }
    let (start, requested_end) = request.range.unwrap_or((0, None));

    // First chunk: also learns the total size from Content-Range.
    let first = match cached_chunk(source, state, start / CHUNK) {
        Ok(chunk) => chunk,
        Err(status) => {
            respond_status(&mut stream, status);
            return;
        }
    };
    let (total, content_type) = {
        let state = state.lock().unwrap_or_else(|e| e.into_inner());
        (state.total, state.content_type.clone())
    };
    let Some(total) = total else {
        respond_status(&mut stream, 502);
        return;
    };
    if start >= total {
        respond_status(&mut stream, 416);
        return;
    }
    let final_end = requested_end
        .map(|end| end.min(total - 1))
        .unwrap_or(total - 1);

    let mut head = format!(
        "HTTP/1.1 206 Partial Content\r\n\
         Content-Range: bytes {start}-{final_end}/{total}\r\n\
         Content-Length: {}\r\n\
         Accept-Ranges: bytes\r\n\
         Connection: close\r\n",
        final_end - start + 1
    );
    if let Some(content_type) = &content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).is_err() || request.head_only {
        return;
    }

    let mut position = start;
    let mut chunk = first;
    loop {
        let offset = (position % CHUNK) as usize;
        let available = chunk.len().saturating_sub(offset);
        let wanted = (final_end - position + 1) as usize;
        let take = available.min(wanted);
        if take == 0 || stream.write_all(&chunk[offset..offset + take]).is_err() {
            return; // client went away (seek/stop), or upstream shrank
        }
        position += take as u64;
        if position > final_end {
            return;
        }
        match cached_chunk(source, state, position / CHUNK) {
            Ok(next) => chunk = next,
            Err(status) => {
                // Truncated body: closing here surfaces as a stream error
                // in GStreamer instead of a silent hang.
                tracing::warn!(
                    "preview proxy upstream stopped at byte {position} of {total} (HTTP {status})"
                );
                return;
            }
        }
    }
}

/// The aligned 1 MiB chunk `index`, from cache or fetched upstream (at most
/// once per proxy, serialized by the state lock). `Err(status)` carries the
/// upstream refusal to pass through.
fn cached_chunk(
    source: &StreamSource,
    state: &Mutex<ProxyState>,
    index: u64,
) -> Result<Arc<Vec<u8>>, u16> {
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(chunk) = state.chunks.get(&index) {
        return Ok(chunk.clone());
    }
    let start = index * CHUNK;
    let end = match state.total {
        Some(total) if start >= total => return Err(416),
        Some(total) => (start + CHUNK - 1).min(total - 1),
        None => start + CHUNK - 1,
    };
    let fetched = fetch_chunk(source, start, end).ok_or(502u16)?;
    if fetched.status != 206 {
        return Err(fetched.status);
    }
    if state.total.is_none() {
        state.total = fetched.total;
        state.content_type = fetched.content_type;
    }
    let chunk = Arc::new(fetched.body);
    if state.cached_bytes + chunk.len() > MAX_CACHE_BYTES {
        state.chunks.clear();
        state.cached_bytes = 0;
    }
    state.cached_bytes += chunk.len();
    state.chunks.insert(index, chunk.clone());
    Ok(chunk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    /// Fake googlevideo: serves bounded ranges, refuses open ones with 403,
    /// exactly the behaviour measured on the real CDN.
    fn fake_upstream(data: Vec<u8>) -> (String, JoinHandle<()>, Arc<AtomicU64>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicU64::new(0));
        let counter = requests.clone();
        let handle = std::thread::spawn(move || {
            for connection in listener.incoming() {
                let Ok(mut stream) = connection else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let data = data.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut range = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':') {
                            if name.trim().eq_ignore_ascii_case("range") {
                                range = Some(value.trim().to_string());
                            }
                        }
                    }
                    let bounded = range
                        .as_deref()
                        .and_then(|r| r.strip_prefix("bytes="))
                        .and_then(|spec| spec.split_once('-'))
                        .and_then(|(s, e)| {
                            Some((s.parse::<usize>().ok()?, e.parse::<usize>().ok()?))
                        });
                    match bounded {
                        Some((start, end)) if start < data.len() => {
                            let end = end.min(data.len() - 1);
                            let body = &data[start..=end];
                            let _ = write!(
                                stream,
                                "HTTP/1.1 206 Partial Content\r\n\
                                 Content-Range: bytes {start}-{end}/{}\r\n\
                                 Content-Length: {}\r\n\
                                 Content-Type: video/mp4\r\n\
                                 Connection: close\r\n\r\n",
                                data.len(),
                                body.len()
                            );
                            let _ = stream.write_all(body);
                        }
                        _ => {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\
                                 Connection: close\r\n\r\n"
                            );
                        }
                    }
                });
            }
        });
        (
            format!("http://127.0.0.1:{port}/videoplayback"),
            handle,
            requests,
        )
    }

    fn http_get(url: &str, range: Option<&str>) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let addr = url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let path = &url[url.find(addr).unwrap() + addr.len()..];
        let mut stream = TcpStream::connect(addr).unwrap();
        let range_line = range.map(|r| format!("Range: {r}\r\n")).unwrap_or_default();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\n{range_line}Connection: close\r\n\r\n"
        )
        .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("response head");
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(n, v)| (n.trim().to_lowercase(), v.trim().to_string()))
            .collect();
        (status, headers, raw[split + 4..].to_vec())
    }

    fn proxy_for(data: Vec<u8>) -> PreviewProxy {
        let (url, _upstream, _requests) = fake_upstream(data);
        // The fake upstream is not a googlevideo host, so build the proxy
        // through the same code path with the host check bypassed by
        // temporarily pointing at the fake via a googlevideo-shaped URL is
        // not possible; instead exercise handle_connection through a real
        // listener here.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = random_token();
        let local_url = format!("http://127.0.0.1:{port}/{token}");
        let shutdown = Arc::new(AtomicBool::new(false));
        let source = StreamSource {
            url,
            headers: Vec::new(),
        };
        let state = Arc::new(Mutex::new(ProxyState::default()));
        let thread_shutdown = shutdown.clone();
        let listener_thread = std::thread::spawn(move || {
            for connection in listener.incoming() {
                if thread_shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = connection else { continue };
                let source = source.clone();
                let state = state.clone();
                let token = token.clone();
                std::thread::spawn(move || handle_connection(stream, &source, &state, &token));
            }
        });
        PreviewProxy {
            local_url,
            shutdown,
            listener_thread: Some(listener_thread),
        }
    }

    #[test]
    fn googlevideo_hosts_are_recognised() {
        assert!(is_googlevideo_url(
            "https://rr1---sn-x.googlevideo.com/videoplayback?expire=1"
        ));
        assert!(is_googlevideo_url("https://googlevideo.com/x"));
        assert!(!is_googlevideo_url("https://www.youtube.com/watch?v=x"));
        assert!(!is_googlevideo_url("https://evilgooglevideo.com/x"));
        assert!(!is_googlevideo_url("/home/user/video.mp4"));
    }

    #[test]
    fn open_range_request_is_served_in_bounded_chunks() {
        // 2.5 MiB: crosses two chunk boundaries.
        let data: Vec<u8> = (0..(2 * 1024 * 1024 + 512 * 1024))
            .map(|i| (i % 251) as u8)
            .collect();
        let proxy = proxy_for(data.clone());
        let (status, headers, body) = http_get(proxy.local_url(), Some("bytes=0-"));
        assert_eq!(status, 206);
        assert_eq!(body, data);
        assert!(headers.iter().any(|(n, v)| n == "content-range"
            && v == &format!("bytes 0-{}/{}", data.len() - 1, data.len())));
    }

    #[test]
    fn seek_range_request_is_served_from_the_offset() {
        let data: Vec<u8> = (0..(3 * 1024 * 1024)).map(|i| (i % 241) as u8).collect();
        let proxy = proxy_for(data.clone());
        let start = 2 * 1024 * 1024 + 100;
        let (status, _headers, body) =
            http_get(proxy.local_url(), Some(&format!("bytes={start}-")));
        assert_eq!(status, 206);
        assert_eq!(body, data[start..]);
    }

    #[test]
    fn repeated_chunk_reads_come_from_cache() {
        let data: Vec<u8> = (0..(2 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
        let (url, _upstream, requests) = fake_upstream(data);
        let source = StreamSource {
            url,
            headers: Vec::new(),
        };
        let state = Mutex::new(ProxyState::default());
        let first = cached_chunk(&source, &state, 0).unwrap();
        let again = cached_chunk(&source, &state, 0).unwrap();
        assert_eq!(first, again);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wrong_token_is_refused() {
        let proxy = proxy_for(vec![1, 2, 3]);
        let bad = format!("{}x", proxy.local_url());
        let (status, _headers, _body) = http_get(&bad, None);
        assert_eq!(status, 404);
    }
}

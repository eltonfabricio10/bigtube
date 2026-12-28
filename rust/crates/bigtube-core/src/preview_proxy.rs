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
//! decoding) and seeks to the tail for the MP4 index, and googlevideo
//! refuses chunks requested in parallel or out of order on one signed URL
//! — measured 2026-12-17/18: previews died a few chunks in with 403.
//! So the proxy downloads the stream itself, sequentially from byte 0
//! like yt-dlp does, into a shared chunk cache; client reads are served
//! from the cache, waiting for the download to reach them. A tail probe
//! therefore waits for the sequential download instead of jumping the
//! queue upstream. A refused chunk is retried briefly before giving up,
//! since the refusal is transient.
//!
//! The cache is a temporary file, not memory: a tail probe can pull the
//! whole stream down before playback starts, and a memory cap would
//! evict the beginning before the player ever reads it on a long video.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::player::StreamSource;

/// Upstream chunk size. 1 MiB bounded ranges were measured served at the
/// head, mid-file and on direct seeks; much larger single ranges were not.
const CHUNK: u64 = 1024 * 1024;
const MAX_REQUEST_HEAD: usize = 16 * 1024;
/// How far ahead of the furthest client read the downloader may run, so
/// previewing a long video does not download all of it up front. A tail
/// probe counts as a read, so it still pulls the download to the end.
const DOWNLOAD_AHEAD_CHUNKS: u64 = 8;
/// Attempts per upstream chunk before a refusal is passed through.
/// googlevideo intermittently answers 403 a few chunks into a long
/// stream and then serves the same range again moments later (measured
/// 2026-12-18 on an 83-minute video: cuts at 1-2 MiB, then the identical
/// sequential requests succeeding), so retries back off over ~30 s
/// instead of giving up inside a second and making the player skip.
const FETCH_ATTEMPTS: u32 = 8;

/// Serializes upstream chunk requests across every proxy. Measured
/// 2026-12-18 on an 83-minute video: video and audio downloading in
/// parallel are both refused with 403 after 1-2 MiB, a single stream
/// alone is served whole, and alternating chunks one request at a time
/// serves both. googlevideo accepts one in-flight range per client, so
/// the two downloaders take turns; each chunk is a fraction of a second
/// and playback reads from cache meanwhile.
static UPSTREAM_LOCK: Mutex<()> = Mutex::new(());

/// State shared by the downloader thread and every connection to one
/// proxy: the chunk cache plus the stream metadata learned from the first
/// upstream response.
#[derive(Default)]
struct ProxyState {
    total: Option<u64>,
    content_type: Option<String>,
    /// Length of each downloaded chunk, by chunk index. The bytes live in
    /// the cache file at `index * CHUNK`.
    chunks: HashMap<u64, usize>,
    /// The sequential download finished (whole stream cached or dropped).
    finished: bool,
    /// Upstream status that ended the download early, if any.
    error: Option<u16>,
    /// Furthest chunk any client has asked for.
    requested_max: u64,
    /// Download the whole stream regardless of client reads. Set when
    /// the player swaps to the cache file: no HTTP client reads then,
    /// so `requested_max` stops advancing and the downloader would
    /// park 8 chunks ahead while file playback runs into the end of
    /// the downloaded prefix (measured 2026-12-18).
    download_all: bool,
    /// Chunks clients are blocked waiting for, with waiter counts. The
    /// downloader serves these first, so a seek to the middle fetches
    /// that chunk next instead of downloading everything before it
    /// (measured 2026-12-18: seeking halfway through a long video
    /// bounced back because the sequential download took minutes to
    /// arrive there).
    waiting: HashMap<u64, usize>,
}

struct Shared {
    state: Mutex<ProxyState>,
    ready: Condvar,
    cache: Arc<File>,
    shutdown: Arc<AtomicBool>,
}

type SharedState = Arc<Shared>;

/// A running proxy for one upstream stream. Dropping it stops the listener;
/// in-flight connections finish on their own (the pipeline is already gone
/// by then, so their writes fail fast).
pub struct PreviewProxy {
    local_url: String,
    shutdown: Arc<AtomicBool>,
    state: SharedState,
    cache_path: PathBuf,
    listener_thread: Option<JoinHandle<()>>,
}

impl PreviewProxy {
    /// The `http://127.0.0.1:<port>/<token>` URL to hand to GStreamer.
    pub fn local_url(&self) -> &str {
        &self.local_url
    }

    /// Path of the on-disk cache file holding the downloaded bytes.
    /// GStreamer cannot seek the fragmented MP4 YouTube serves over
    /// HTTP (measured 2026-12-18: seekable query true, seek refused),
    /// but the same bytes as a local file seek fine, so the player
    /// swaps to this file when a seek is requested.
    pub fn cache_path(&self) -> &std::path::Path {
        &self.cache_path
    }

    /// Bytes downloaded contiguously from the start of the stream.
    pub fn cached_prefix_bytes(&self) -> u64 {
        let state = self.state.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut prefix = 0u64;
        let mut index = 0u64;
        while let Some(len) = state.chunks.get(&index) {
            prefix += *len as u64;
            index += 1;
        }
        prefix
    }

    /// Keep downloading the whole stream into the cache file even
    /// though no HTTP client is reading from the proxy anymore.
    pub fn download_all(&self) {
        {
            let mut state = self.state.state.lock().unwrap_or_else(|e| e.into_inner());
            state.download_all = true;
        }
        self.state.ready.notify_all();
    }

    /// Total stream size, once the first upstream response landed.
    pub fn total_bytes(&self) -> Option<u64> {
        self.state
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total
    }
}

impl Drop for PreviewProxy {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.state.ready.notify_all();
        // Unlink now; in-flight readers keep the open file descriptor.
        let _ = std::fs::remove_file(&self.cache_path);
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
    start_proxy(source)
}

/// Proxy any HTTP source, googlevideo or not. Diagnostic/test hook: the
/// player harness points this at a local server that refuses open-ended
/// ranges the way googlevideo does, proving mpv-through-proxy plays
/// where mpv direct gets 403.
pub fn proxy_any(source: &StreamSource) -> Option<PreviewProxy> {
    start_proxy(source)
}

/// Start the proxy and its sequential downloader for `source`.
fn start_proxy(source: &StreamSource) -> Option<PreviewProxy> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = random_token();
    let local_url = format!("http://127.0.0.1:{port}/{token}");
    let cache_path = std::env::temp_dir().join(format!(
        "bigtube-preview-{}-{token}.tmp",
        std::process::id()
    ));
    let cache = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&cache_path)
        .ok()?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let state: SharedState = Arc::new(Shared {
        state: Mutex::new(ProxyState::default()),
        ready: Condvar::new(),
        cache: Arc::new(cache),
        shutdown: shutdown.clone(),
    });
    {
        let source = source.clone();
        let state = state.clone();
        let shutdown = shutdown.clone();
        std::thread::spawn(move || download_sequentially(source, state, shutdown));
    }
    let thread_shutdown = shutdown.clone();
    let listener_state = state.clone();
    let listener_thread = std::thread::spawn(move || {
        for connection in listener.incoming() {
            if thread_shutdown.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = connection else { continue };
            let state = listener_state.clone();
            let token = token.clone();
            std::thread::spawn(move || handle_connection(stream, &state, &token));
        }
    });
    Some(PreviewProxy {
        local_url,
        shutdown,
        state,
        cache_path,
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
fn make_agent() -> ureq::Agent {
    // Read timeout is per socket read, not per chunk: 60s let a hung
    // upstream freeze the preview on the first frame in silence for
    // minutes across retries (slow/oscillating network, 2026-12-27).
    // 15s still rides out a slow link delivering a 1 MiB chunk.
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(15))
        .build()
}

fn fetch_chunk(
    agent: &mut ureq::Agent,
    source: &StreamSource,
    start: u64,
    end: u64,
    shutdown: &AtomicBool,
) -> Option<UpstreamChunk> {
    let mut last = None;
    for attempt in 0..FETCH_ATTEMPTS {
        // A dropped proxy (track/playlist switch) must stop competing
        // for the upstream immediately: googlevideo refuses parallel
        // streams from one IP, so a zombie retry loop 403s the NEW
        // track's chunks and playback skips (log 2026-12-27).
        if shutdown.load(Ordering::SeqCst) {
            return None;
        }
        if attempt > 0 {
            let backoff_ms = (500u64 << (attempt - 1)).min(8_000);
            std::thread::sleep(Duration::from_millis(backoff_ms));
        }
        let fetched = {
            let _turn = UPSTREAM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            fetch_chunk_once(agent, source, start, end)
        };
        match fetched {
            Some(chunk) if chunk.status == 206 => return Some(chunk),
            Some(chunk) if chunk.status == 403 || chunk.status == 429 || chunk.status >= 500 => {
                tracing::warn!(
                    "preview proxy chunk at byte {start} refused HTTP {} (attempt {}/{FETCH_ATTEMPTS})",
                    chunk.status,
                    attempt + 1
                );
                last = Some(chunk);
                // A connection googlevideo has turned against keeps
                // refusing every retry on it (403 at the second chunk,
                // log 2026-12-27). Halfway through the attempts, drop
                // the agent so the rest ride a fresh connection; the
                // measured same-connection rule is about the happy
                // path, not about insisting on a poisoned one.
                if attempt == FETCH_ATTEMPTS / 2 {
                    *agent = make_agent();
                }
            }
            // Transport failure (reset/timeout): retry like a refusal.
            // Returning at once turned a one-off reset at the second
            // chunk into a 502 and a skipped track (log 2026-12-27),
            // despite the retry this function promises.
            None => {
                tracing::warn!(
                    "preview proxy chunk at byte {start} failed (attempt {}/{FETCH_ATTEMPTS})",
                    attempt + 1
                );
            }
            other => return other,
        }
    }
    last
}

fn fetch_chunk_once(
    agent: &ureq::Agent,
    source: &StreamSource,
    start: u64,
    end: u64,
) -> Option<UpstreamChunk> {
    // Deliberately no forwarded headers; the signed URL carries its own
    // authorization. What matters is the connection: the agent is shared
    // by every chunk of one stream so ranges ride the same keep-alive
    // connection, like yt-dlp's downloader. Measured 2026-12-18 on an
    // 83-minute video, a fresh connection per chunk is refused with 403
    // after the first 1 MiB, while the same sequential ranges on one
    // connection are served whole.
    let request = agent
        .get(&source.url)
        .set("Range", &format!("bytes={start}-{end}"));
    match request.call() {
        Ok(response) => {
            let status = response.status();
            let total = response
                .header("Content-Range")
                .and_then(parse_content_range_total);
            let content_type = response.header("Content-Type").map(str::to_string);
            let mut body = Vec::new();
            if let Err(error) = response.into_reader().read_to_end(&mut body) {
                tracing::warn!(
                    "preview proxy upstream body read failed at byte {start}: {error} ({} bytes read)",
                    body.len()
                );
                return None;
            }
            // A short body against a known total is a truncated transfer,
            // not a usable chunk; returning None makes the caller retry.
            if status == 206 {
                if let Some(total) = total {
                    let expected = (end.min(total.saturating_sub(1)) + 1).saturating_sub(start);
                    if body.len() as u64 != expected {
                        tracing::warn!(
                            "preview proxy upstream short body at byte {start}: got {} of {expected} bytes",
                            body.len()
                        );
                        return None;
                    }
                }
            }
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

fn handle_connection(mut stream: TcpStream, state: &SharedState, token: &str) {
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
    let first = match cached_chunk(state, start / CHUNK) {
        Ok(chunk) => chunk,
        Err(status) => {
            if !state.shutdown.load(Ordering::SeqCst) {
                tracing::warn!("preview proxy first chunk at byte {start} failed (HTTP {status})");
            }
            respond_status(&mut stream, status);
            return;
        }
    };
    let (total, content_type) = {
        let state = state.state.lock().unwrap_or_else(|e| e.into_inner());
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
        match cached_chunk(state, position / CHUNK) {
            Ok(next) => chunk = next,
            Err(status) => {
                // Truncated body: closing here surfaces as a stream error
                // in GStreamer instead of a silent hang. A shutdown abort
                // (track/playlist switch) is not an upstream failure and
                // must not log as one (log 2026-12-27: finished download
                // surfaced here as HTTP 502 on every switch).
                if !state.shutdown.load(Ordering::SeqCst) {
                    tracing::warn!(
                        "preview proxy upstream stopped at byte {position} of {total} (HTTP {status})"
                    );
                }
                return;
            }
        }
    }
}

/// The aligned 1 MiB chunk `index`, waiting for the sequential download
/// to reach it. `Err(status)` carries the upstream refusal to pass through.
fn cached_chunk(state: &SharedState, index: u64) -> Result<Vec<u8>, u16> {
    let len = {
        let mut guard = state.state.lock().unwrap_or_else(|e| e.into_inner());
        if index > guard.requested_max {
            guard.requested_max = index;
        }
        *guard.waiting.entry(index).or_insert(0) += 1;
        state.ready.notify_all();
        let result = loop {
            if let Some(len) = guard.chunks.get(&index) {
                break Ok(*len);
            }
            if let Some(total) = guard.total {
                if index * CHUNK >= total {
                    break Err(416);
                }
            }
            if let Some(status) = guard.error {
                break Err(status);
            }
            if guard.finished {
                break Err(502);
            }
            guard = state.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
        };
        if let Some(count) = guard.waiting.get_mut(&index) {
            *count -= 1;
            if *count == 0 {
                guard.waiting.remove(&index);
            }
        }
        result?
    };
    let mut buf = vec![0u8; len];
    state
        .cache
        .read_exact_at(&mut buf, index * CHUNK)
        .map_err(|_| 502u16)?;
    Ok(buf)
}

/// Fetch the whole stream chunk by chunk, in order, into the cache.
/// Stops at the end of the stream, on a persistent refusal, or when the
/// proxy is dropped.
fn download_sequentially(source: StreamSource, state: SharedState, shutdown: Arc<AtomicBool>) {
    // One agent for the whole stream: its connection pool reuses the
    // keep-alive connection across chunks (see fetch_chunk_once).
    let mut agent = make_agent();
    let mut index = 0u64;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let total = {
            let mut guard = state.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                // A client blocked on a missing chunk wins: jump straight
                // to it (seek), then keep going from there.
                if let Some(waiting) = guard
                    .waiting
                    .keys()
                    .filter(|i| !guard.chunks.contains_key(i))
                    .min()
                    .copied()
                {
                    index = waiting;
                    break;
                }
                if guard.chunks.contains_key(&index) {
                    index += 1;
                    continue;
                }
                if let Some(total) = guard.total {
                    if index * CHUNK >= total {
                        // Past the end: backfill the lowest missing chunk
                        // (a seek may have jumped over some), or finish
                        // when the whole stream is cached.
                        let missing =
                            (0..total.div_ceil(CHUNK)).find(|i| !guard.chunks.contains_key(i));
                        match missing {
                            Some(missing) => index = missing,
                            None => break,
                        }
                    }
                }
                if guard.download_all || index <= guard.requested_max + DOWNLOAD_AHEAD_CHUNKS {
                    break;
                }
                guard = state.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            guard.total
        };
        if let Some(total) = total {
            if index * CHUNK >= total {
                let guard = state.state.lock().unwrap_or_else(|e| e.into_inner());
                let complete = (0..total.div_ceil(CHUNK)).all(|i| guard.chunks.contains_key(&i));
                if complete {
                    break;
                }
            }
        }
        let start = index * CHUNK;
        let end = match total {
            Some(total) => (start + CHUNK - 1).min(total - 1),
            None => start + CHUNK - 1,
        };
        match fetch_chunk(&mut agent, &source, start, end, &shutdown) {
            Some(fetched) if fetched.status == 206 => {
                let done = fetched.body.is_empty();
                let written = done || state.cache.write_all_at(&fetched.body, start).is_ok();
                {
                    let mut state = state.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.total.is_none() {
                        state.total = fetched.total;
                        state.content_type = fetched.content_type;
                    }
                    if !written {
                        state.error = Some(502);
                    } else if !done {
                        state.chunks.insert(index, fetched.body.len());
                    }
                }
                state.ready.notify_all();
                if done || !written {
                    break;
                }
                index += 1;
            }
            Some(fetched) => {
                let mut state = state.state.lock().unwrap_or_else(|e| e.into_inner());
                state.error = Some(fetched.status);
                break;
            }
            None => {
                if !shutdown.load(Ordering::SeqCst) {
                    let mut state = state.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.error = Some(502);
                }
                break;
            }
        }
    }
    {
        let mut guard = state.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.finished = true;
    }
    state.ready.notify_all();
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
        // The fake upstream is not a googlevideo host, so start the proxy
        // directly instead of through the host check.
        let source = StreamSource {
            url,
            headers: Vec::new(),
        };
        start_proxy(&source).expect("proxy starts")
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
        let proxy = start_proxy(&source).expect("proxy starts");
        let first = cached_chunk(&proxy.state, 0).unwrap();
        let again = cached_chunk(&proxy.state, 0).unwrap();
        assert_eq!(first, again);
        // The downloader fetched each chunk exactly once, in order, even
        // though chunk 0 was read twice.
        let last = cached_chunk(&proxy.state, 1).unwrap();
        assert_eq!(last.len(), 1024 * 1024);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn tail_first_then_reading_the_head_still_works() {
        // A tail probe pulls the sequential download to the end; the head
        // must still be readable afterwards (disk cache, no eviction).
        let data: Vec<u8> = (0..(3 * 1024 * 1024)).map(|i| (i % 241) as u8).collect();
        let proxy = proxy_for(data.clone());
        let tail_start = data.len() - 100;
        let (status, _headers, body) =
            http_get(proxy.local_url(), Some(&format!("bytes={tail_start}-")));
        assert_eq!(status, 206);
        assert_eq!(body, data[tail_start..]);
        let (status, _headers, body) = http_get(proxy.local_url(), Some("bytes=0-99"));
        assert_eq!(status, 206);
        assert_eq!(body, data[..100]);
    }

    #[test]
    fn wrong_token_is_refused() {
        let proxy = proxy_for(vec![1, 2, 3]);
        let bad = format!("{}x", proxy.local_url());
        let (status, _headers, _body) = http_get(&bad, None);
        assert_eq!(status, 404);
    }
}

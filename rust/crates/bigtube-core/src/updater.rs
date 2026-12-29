//! Auto-download/update of the external `yt-dlp` and `deno` binaries.
//! Ported from `core/updater.py`.
//!
//! Unlike the Python original (which reaches into `ConfigManager`), these
//! functions take explicit target paths so the layer stays decoupled. The
//! caller passes `ConfigManager::yt_dlp_path` / `deno_path`.

use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const YT_DLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux";
const DENO_URL: &str =
    "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-unknown-linux-gnu.zip";
const YT_DLP_LATEST_API: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";

/// Outcome of a startup update check for yt-dlp.
#[derive(Debug, Default, Clone)]
pub struct UpdateCheck {
    pub local: Option<String>,
    pub latest: Option<String>,
}

impl UpdateCheck {
    /// True only when both versions are known, valid, and differ — so a flaky
    /// network or a missing binary never produces a false "update available".
    pub fn update_available(&self) -> bool {
        match (self.local.as_deref(), self.latest.as_deref()) {
            (Some(local), Some(latest)) => {
                !latest.is_empty() && !matches!(local, "" | "Unknown" | "Error") && local != latest
            }
            _ => false,
        }
    }
}

/// Compare the installed yt-dlp version against the latest GitHub release.
/// Best-effort and blocking — run off the UI thread.
pub fn check_yt_dlp_update(yt_dlp_path: &Path) -> UpdateCheck {
    UpdateCheck {
        local: get_local_version(yt_dlp_path),
        latest: latest_yt_dlp_version(),
    }
}

/// Latest yt-dlp version tag from GitHub's release API (e.g. "2024.08.06"),
/// which matches `yt-dlp --version`. `None` on any network/parse error.
pub fn latest_yt_dlp_version() -> Option<String> {
    let bytes = download(YT_DLP_LATEST_API, Duration::from_secs(15)).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    json.get("tag_name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Query the local yt-dlp binary's version (`get_local_version`).
/// `None` if missing; `"Unknown"`/`"Error"` mirror the Python sentinels.
pub fn get_local_version(yt_dlp_path: &Path) -> Option<String> {
    if !yt_dlp_path.exists() {
        return None;
    }
    match Command::new(yt_dlp_path).arg("--version").output() {
        Ok(out) if out.status.success() => {
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Ok(_) => Some("Unknown".to_string()),
        Err(e) => {
            tracing::error!("Error checking yt-dlp version: {e}");
            Some("Error".to_string())
        }
    }
}

/// Progress callback for a streaming download: `(downloaded_bytes,
/// total_bytes)`. `total` is `None` when the server sends no `Content-Length`
/// (the UI should then show an indeterminate/pulsing bar).
pub type DownloadProgress<'a> = dyn FnMut(u64, Option<u64>) + 'a;

/// Download the latest yt-dlp binary (`update_yt_dlp`).
/// Returns `(success, version_or_error)`.
pub fn update_yt_dlp(yt_dlp_path: &Path) -> (bool, String) {
    update_yt_dlp_with_progress(yt_dlp_path, &mut |_, _| {})
}

/// Like [`update_yt_dlp`], but streams the download and reports byte progress
/// through `progress` so the UI can show a real percentage.
pub fn update_yt_dlp_with_progress(
    yt_dlp_path: &Path,
    progress: &mut DownloadProgress,
) -> (bool, String) {
    tracing::info!("Downloading yt-dlp to: {}", yt_dlp_path.display());
    match install_yt_dlp(YT_DLP_URL, yt_dlp_path, progress) {
        Ok(version) => {
            tracing::info!("yt-dlp installed successfully! Version: {version}");
            (true, version)
        }
        Err(e) => {
            tracing::error!("Critical error updating yt-dlp: {e}");
            (false, e.to_string())
        }
    }
}

fn install_yt_dlp(
    url: &str,
    target: &Path,
    progress: &mut DownloadProgress,
) -> std::io::Result<String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".bigtube-dl.")
        .tempfile_in(parent)?;
    download_resumable(url, temp.as_file_mut(), progress)?;
    temp.as_file().sync_all()?;
    set_executable(temp.path())?;
    // Close the writable descriptor before executing the downloaded file.
    let temp = temp.into_temp_path();
    // Never replace a working installation with a truncated or invalid binary.
    let version = get_local_version(&temp)
        .filter(|v| !matches!(v.as_str(), "" | "Unknown" | "Error"))
        .ok_or_else(|| std::io::Error::other("downloaded yt-dlp failed version validation"))?;
    temp.persist(target)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(version)
}

/// Download to a same-directory temporary file. Retry interrupted transfers
/// with Range only when the server supplied a validator for the same asset.
fn download_resumable(
    url: &str,
    file: &mut std::fs::File,
    progress: &mut DownloadProgress,
) -> std::io::Result<()> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .timeout_write(Duration::from_secs(20))
        .build();
    let mut etag: Option<String> = None;
    let mut last_error = None;
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(1 << (attempt - 1)));
        }
        let result = (|| {
            let mut offset = file.metadata()?.len();
            if etag.is_none() {
                file.set_len(0)?;
                offset = 0;
            }
            file.seek(SeekFrom::Start(offset))?;
            let mut request = agent
                .get(url)
                .set("User-Agent", "bigtube")
                .set("Accept-Encoding", "identity");
            if offset > 0 {
                request = request
                    .set("Range", &format!("bytes={offset}-"))
                    .set("If-Range", etag.as_deref().unwrap());
            }
            let response = request
                .call()
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            let total = if response.status() == 206 {
                let range = response
                    .header("Content-Range")
                    .and_then(|s| s.strip_prefix("bytes "))
                    .and_then(|s| s.split_once('/'))
                    .and_then(|(span, total)| {
                        Some((
                            span.split_once('-')?.0.parse::<u64>().ok()?,
                            total.parse::<u64>().ok()?,
                        ))
                    });
                let Some((start, total)) = range else {
                    return Err(std::io::Error::other("invalid Content-Range"));
                };
                if start != offset || (offset > 0 && response.header("ETag") != etag.as_deref()) {
                    etag = None;
                    return Err(std::io::Error::other(
                        "download asset changed or range mismatch",
                    ));
                }
                Some(total)
            } else if response.status() == 200 {
                file.set_len(0)?;
                file.seek(SeekFrom::Start(0))?;
                offset = 0;
                response
                    .header("Content-Length")
                    .and_then(|s| s.parse::<u64>().ok())
            } else {
                return Err(std::io::Error::other("unexpected download status"));
            };
            etag = response
                .header("ETag")
                .filter(|s| !s.starts_with("W/"))
                .map(str::to_owned);
            let mut reader = response.into_reader();
            let mut downloaded = offset;
            let mut chunk = [0u8; 64 * 1024];
            progress(downloaded, total);
            loop {
                let n = reader.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                file.write_all(&chunk[..n])?;
                downloaded += n as u64;
                progress(downloaded, total);
            }
            if downloaded == 0 || total.is_some_and(|n| n != downloaded) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "incomplete yt-dlp download",
                ));
            }
            Ok(())
        })();
        match result {
            Ok(()) => return Ok(()),
            Err(error) => {
                tracing::warn!("yt-dlp download attempt {} failed: {error}", attempt + 1);
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::other("download failed")))
}

/// Download and extract the Deno runtime (`update_deno`).
pub fn update_deno(deno_path: &Path) -> bool {
    update_deno_with_progress(deno_path, &mut |_, _| {})
}

/// Like [`update_deno`], but streams the download and reports byte progress.
pub fn update_deno_with_progress(deno_path: &Path, progress: &mut DownloadProgress) -> bool {
    tracing::info!("Downloading Deno to: {}", deno_path.display());
    let zip_bytes = match download_with_progress(DENO_URL, Duration::from_secs(60), progress) {
        Ok(b) => b,
        Err(e) => {
            tracing::error!("Failed to download Deno: {e}");
            return false;
        }
    };
    match extract_deno(&zip_bytes) {
        Ok(bin) => match write_executable(deno_path, &bin) {
            Ok(()) => {
                tracing::info!("Deno installed successfully!");
                true
            }
            Err(e) => {
                tracing::error!("Failed to write Deno: {e}");
                false
            }
        },
        Err(e) => {
            tracing::error!("Failed to extract Deno: {e}");
            false
        }
    }
}

/// Download missing binaries (`ensure_exists`). Blocking; run off the UI thread.
pub fn ensure_exists(yt_dlp_path: &Path, deno_path: &Path) {
    if !yt_dlp_path.exists() {
        tracing::info!("yt-dlp missing. Starting auto-download...");
        update_yt_dlp(yt_dlp_path);
    }
    if !deno_path.exists() {
        tracing::info!("Deno runtime missing. Starting auto-download...");
        update_deno(deno_path);
    }
}

fn download(url: &str, timeout: Duration) -> std::io::Result<Vec<u8>> {
    download_with_progress(url, timeout, &mut |_, _| {})
}

/// Stream a download in chunks, invoking `progress(downloaded, total)` as bytes
/// arrive (once up-front with `0`, then after every chunk). Same truncation and
/// empty-body guards as the buffered path.
fn download_with_progress(
    url: &str,
    timeout: Duration,
    progress: &mut DownloadProgress,
) -> std::io::Result<Vec<u8>> {
    let agent = ureq::AgentBuilder::new().timeout(timeout).build();
    let resp = agent
        .get(url)
        // GitHub's API rejects requests without a User-Agent (HTTP 403).
        .set("User-Agent", "bigtube")
        .call()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    // Capture the advertised length first: a connection dropped mid-transfer
    // otherwise returns the partial bytes as a clean EOF, and we'd write a
    // truncated binary over a working one.
    let expected: Option<u64> = resp.header("Content-Length").and_then(|s| s.parse().ok());
    let mut reader = resp.into_reader();
    let mut buf = Vec::with_capacity(expected.unwrap_or(0) as usize);
    let mut chunk = [0u8; 64 * 1024];
    progress(0, expected);
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        progress(buf.len() as u64, expected);
    }
    if let Some(expected) = expected {
        if buf.len() as u64 != expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("truncated download: got {} of {expected} bytes", buf.len()),
            ));
        }
    }
    if buf.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "empty download",
        ));
    }
    Ok(buf)
}

fn extract_deno(zip_bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut file = archive
        .by_name("deno")
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::NotFound, "deno binary not found"))?;
    let mut bin = Vec::new();
    file.read_to_end(&mut bin)?;
    Ok(bin)
}

fn write_executable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    // Write to a temp file in the SAME dir, fsync, mark it executable, then
    // atomically rename onto `path`. A dropped/killed write can no longer leave
    // a truncated binary in place of a working one — the old binary survives
    // until the complete new one is fully on disk.
    let mut tmp = tempfile::Builder::new()
        .prefix(".bigtube-dl.")
        .tempfile_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    set_executable(tmp.path())?;
    tmp.persist(path)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(perms.mode() | 0o111); // +x for u/g/o
    std::fs::set_permissions(path, perms)
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{download_resumable, install_yt_dlp, write_executable, UpdateCheck};

    #[test]
    fn interrupted_download_resumes_with_matching_validator() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut headers = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    headers.push_str(&line);
                }
                if attempt == 0 {
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nhello").unwrap();
                } else {
                    let headers = headers.to_lowercase();
                    assert!(headers.contains("range: bytes=5-"));
                    assert!(headers.contains("if-range: \"v1\""));
                    stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nContent-Range: bytes 5-9/10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nworld").unwrap();
                }
            }
        });
        let mut file = tempfile::tempfile().unwrap();
        download_resumable(&url, &mut file, &mut |_, _| {}).unwrap();
        server.join().unwrap();
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut data = String::new();
        file.read_to_string(&mut data).unwrap();
        assert_eq!(data, "helloworld");
    }

    #[cfg(unix)]
    #[test]
    fn invalid_download_does_not_replace_installed_binary() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\noops")
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("yt-dlp");
        std::fs::write(&target, b"old").unwrap();
        assert!(install_yt_dlp(&url, &target, &mut |_, _| {}).is_err());
        server.join().unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"old");
    }

    #[test]
    fn write_executable_writes_content_and_sets_exec_bit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bin/yt-dlp");
        write_executable(&path, b"#!/bin/sh\necho hi\n").unwrap();
        assert!(path.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"#!/bin/sh\necho hi\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "executable bit not set");
        }
        // No stray temp file left behind in the target dir.
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".bigtube-dl."))
            .collect();
        assert!(leftovers.is_empty(), "temp file was not renamed away");
    }

    #[test]
    fn write_executable_replaces_existing_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("yt-dlp");
        write_executable(&path, b"old").unwrap();
        write_executable(&path, b"new-and-longer").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new-and-longer");
    }

    fn check(local: Option<&str>, latest: Option<&str>) -> UpdateCheck {
        UpdateCheck {
            local: local.map(str::to_string),
            latest: latest.map(str::to_string),
        }
    }

    #[test]
    fn update_available_only_when_versions_differ_and_valid() {
        // Different valid versions → update available.
        assert!(check(Some("2024.01.01"), Some("2024.08.06")).update_available());
        // Same version → none.
        assert!(!check(Some("2024.08.06"), Some("2024.08.06")).update_available());
        // Missing local (not installed) → never (the installer path handles it).
        assert!(!check(None, Some("2024.08.06")).update_available());
        // Network failure (no latest) → never a false positive.
        assert!(!check(Some("2024.01.01"), None).update_available());
        // Sentinels from a broken local binary → never.
        assert!(!check(Some("Unknown"), Some("2024.08.06")).update_available());
        assert!(!check(Some("Error"), Some("2024.08.06")).update_available());
    }
}

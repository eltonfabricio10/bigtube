//! Short-lived, shared yt-dlp metadata cache for the preview player.
//! mpv still handles the resolved streams and their headers through its hook.
use std::ffi::{OsStr, OsString};
use std::hash::{Hash, Hasher};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub const FORMAT: &str = "bv[height=360]+ba/b[height=360]/bv[height<360]+ba/b[height<360]";
pub const MUXED_FORMAT: &str = "b[height=360]/b[height<360]";
const TTL: Duration = Duration::from_secs(90);

pub struct PreviewCache {
    dir: tempfile::TempDir,
    workers: AtomicUsize,
    first_generation: AtomicUsize,
    closed: AtomicBool,
}

// Match the arguments used by mpv's ytdl hook so prefetch and playback
// share the same cached extraction result.
fn stream_arguments(url: &str) -> Vec<OsString> {
    [
        "--no-warnings",
        "-J",
        "--flat-playlist",
        "--sub-format",
        "ass/srt/best",
        "--format",
        FORMAT,
        "--sub-langs",
        "none",
        "--write-srt",
        "--no-playlist",
        "--",
        url,
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn key(args: &[OsString]) -> String {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    args.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

impl PreviewCache {
    pub fn new(executable: &str) -> io::Result<Arc<Self>> {
        let dir = tempfile::Builder::new()
            .prefix("bigtube-preview-")
            .tempdir()?;
        let app = std::env::current_exe()?;
        let wrapper = format!(
            "#!/bin/sh\n[ \"$1\" = \"--bigtube-probe\" ] && exit 0\nexec {} --preview-ytdl-wrapper {} \"$@\"\n",
            shell_quote(&app.to_string_lossy()),
            shell_quote(&dir.path().to_string_lossy()),
        );
        let path = dir.path().join("yt-dlp-preview");
        std::fs::write(&path, wrapper)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        // Some systems mount the temporary directory with noexec.
        if !Command::new(&path)
            .arg("--bigtube-probe")
            .status()?
            .success()
        {
            return Err(io::Error::other("preview wrapper cannot be executed"));
        }
        let cache = Arc::new(Self {
            dir,
            workers: AtomicUsize::new(0),
            first_generation: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        });
        cache.set_executable(Path::new(executable))?;
        Ok(cache)
    }

    pub fn wrapper(&self) -> PathBuf {
        self.dir.path().join("yt-dlp-preview")
    }

    pub fn invalidate(&self, url: &str) {
        let path = self
            .dir
            .path()
            .join(format!("{}.json", key(&stream_arguments(url))));
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!("could not invalidate preview cache: {error}");
            }
        }
    }

    pub fn cleanup(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.first_generation.fetch_add(1, Ordering::AcqRel);
        if let Err(error) = std::fs::remove_dir_all(self.dir.path()) {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!("could not remove preview cache: {error}");
            }
        }
    }

    pub fn set_executable(&self, path: &Path) -> io::Result<()> {
        let temp = self.dir.path().join("executable.tmp");
        std::fs::write(&temp, path.as_os_str().as_encoded_bytes())?;
        std::fs::rename(temp, self.dir.path().join("executable"))
    }

    pub fn prefetch(self: &Arc<Self>, url: String) {
        self.prefetch_with_age(url, TTL);
    }

    /// The first search result should not be dropped when hover or queue
    /// prefetches occupy both workers. Supersede older search requests.
    pub fn prefetch_first(self: &Arc<Self>, url: String) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let generation = self.first_generation.fetch_add(1, Ordering::AcqRel) + 1;
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let cache = self.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            loop {
                if cache.closed.load(Ordering::Acquire)
                    || cache.first_generation.load(Ordering::Acquire) != generation
                    || started.elapsed() > Duration::from_secs(20)
                {
                    return;
                }
                let workers = cache.workers.load(Ordering::Acquire);
                if workers < 2
                    && cache
                        .workers
                        .compare_exchange(workers, workers + 1, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let result = resolve_with_age(cache.dir.path(), &stream_arguments(&url), TTL);
            cache.workers.fetch_sub(1, Ordering::AcqRel);
            match result {
                Ok((_, _, 0)) => tracing::info!(
                    "first result prefetched in {} ms",
                    started.elapsed().as_millis()
                ),
                _ => tracing::warn!("first result prefetch failed"),
            }
        });
    }

    pub fn refresh_soon(self: &Arc<Self>, url: String) {
        self.prefetch_with_age(url, Duration::from_secs(30));
    }

    fn prefetch_with_age(self: &Arc<Self>, url: String, max_age: Duration) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        if self.workers.fetch_add(1, Ordering::AcqRel) >= 2 {
            self.workers.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        let cache = self.clone();
        std::thread::spawn(move || {
            let args = stream_arguments(&url);
            let _ = resolve_with_age(cache.dir.path(), &args, max_age);
            cache.workers.fetch_sub(1, Ordering::AcqRel);
        });
    }
}

fn fresh(path: &Path, max_age: Duration) -> bool {
    path.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < max_age)
}

fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().extension() == Some(OsStr::new("json")))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|(time, _)| *time);
    let excess = files.len().saturating_sub(16);
    for (index, (_, path)) in files.into_iter().enumerate() {
        if index < excess || !fresh(&path, TTL) {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct Pending(PathBuf);
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn executable(dir: &Path) -> io::Result<OsString> {
    let bytes = std::fs::read(dir.join("executable"))?;
    use std::os::unix::ffi::OsStringExt;
    Ok(OsString::from_vec(bytes))
}

// Both the foreground hook and background prefetch use the same lock and
// argument key. Only successful JSON results are cached.
fn resolve(dir: &Path, args: &[OsString]) -> io::Result<(Vec<u8>, Vec<u8>, i32)> {
    resolve_with_age(dir, args, TTL)
}

fn resolve_with_age(
    dir: &Path,
    args: &[OsString],
    max_age: Duration,
) -> io::Result<(Vec<u8>, Vec<u8>, i32)> {
    prune(dir);
    let key = key(args);
    let json = dir.join(format!("{key}.json"));
    let pending = dir.join(format!("{key}.pending"));
    let started = Instant::now();
    let _pending = loop {
        if fresh(&json, max_age) {
            if let Ok(data) = std::fs::read(&json) {
                return Ok((data, Vec::new(), 0));
            }
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&pending)
        {
            Ok(_) => break Pending(pending),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if started.elapsed() > Duration::from_secs(20) {
                    // Do not hold a foreground request indefinitely.
                    let out = Command::new(executable(dir)?).args(args).output()?;
                    return Ok((out.stdout, out.stderr, out.status.code().unwrap_or(1)));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    };
    // Another worker may have published just before we acquired the lock.
    if fresh(&json, max_age) {
        if let Ok(data) = std::fs::read(&json) {
            return Ok((data, Vec::new(), 0));
        }
    }
    let out = Command::new(executable(dir)?).args(args).output()?;
    if out.status.success() && serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok() {
        let temp = dir.join(format!("{key}.tmp"));
        if std::fs::write(&temp, &out.stdout).is_ok() {
            let _ = std::fs::rename(temp, json);
        }
    }
    Ok((out.stdout, out.stderr, out.status.code().unwrap_or(1)))
}

pub fn run_wrapper() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new("--preview-ytdl-wrapper")) {
        return false;
    }
    let Some(dir) = args.next() else {
        std::process::exit(1)
    };
    let args: Vec<_> = args.collect();
    match resolve(Path::new(&dir), &args) {
        Ok((stdout, stderr, status)) => {
            let _ = io::stdout().write_all(&stdout);
            let _ = io::stderr().write_all(&stderr);
            std::process::exit(status);
        }
        Err(e) => {
            eprintln!("preview resolver: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalidating_removes_only_the_requested_preview() {
        let cache = PreviewCache::new("/unused/yt-dlp").unwrap();
        let first = "https://example.test/first";
        let second = "https://example.test/second";
        let path = |url| {
            cache
                .dir
                .path()
                .join(format!("{}.json", key(&stream_arguments(url))))
        };
        std::fs::write(path(first), b"{}").unwrap();
        std::fs::write(path(second), b"{}").unwrap();
        cache.invalidate(first);
        assert!(!path(first).exists());
        assert!(path(second).exists());
    }

    #[test]
    fn cleanup_removes_session_directory_even_with_shared_references() {
        let cache = PreviewCache::new("/unused/yt-dlp").unwrap();
        let other = cache.clone();
        let dir = cache.dir.path().to_path_buf();
        std::fs::write(dir.join("sample.json"), b"{}").unwrap();
        cache.cleanup();
        assert!(!dir.exists());
        other.cleanup();
        assert!(other.closed.load(Ordering::Acquire));
    }

    #[test]
    fn keys_include_url_and_options() {
        assert_eq!(
            key(&stream_arguments("https://example.test/a")),
            key(&stream_arguments("https://example.test/a"))
        );
        assert_ne!(
            key(&stream_arguments("https://example.test/a")),
            key(&stream_arguments("https://example.test/b"))
        );
        let mut changed = stream_arguments("https://example.test/a");
        changed.push("extra".into());
        assert_ne!(
            key(&changed),
            key(&stream_arguments("https://example.test/a"))
        );
    }

    #[test]
    fn shell_paths_are_quoted() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn concurrent_requests_share_one_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("resolver");
        let count = dir.path().join("count");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf x >> {}\nsleep 0.15\nprintf '{{\"ok\":true}}'\n",
                shell_quote(&count.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            dir.path().join("executable"),
            script.as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let path = dir.path();
                scope.spawn(move || {
                    let (data, _, status) =
                        resolve(path, &stream_arguments("https://example.test/a")).unwrap();
                    assert_eq!(status, 0);
                    assert_eq!(data, br#"{"ok":true}"#);
                });
            }
        });
        assert_eq!(std::fs::read(count).unwrap(), b"x");
    }
}

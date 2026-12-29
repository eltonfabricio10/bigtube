//! yt-dlp wrapper: metadata fetch, format parsing, and downloading with live
//! progress, pause and cancel. Ported from `core/downloader.py`.
//!
//! Command construction and JSON parsing are pure functions (testable without a
//! real yt-dlp, matching the Python test suite). The download loop reads merged
//! stdout/stderr on a thread and detects stalls via an idle timeout.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{self, ConfigManager};
use crate::enums::FileExt;
use crate::errors::BigTubeError;
use crate::helpers::is_youtube_url;
use crate::process::{new_process_group, run_with_timeout, signal_group, terminate_group};
use crate::progress::{Progress, ProgressFn, StatusCode};
use crate::util::{lock, which};
use crate::validators::{retry_with_backoff, sanitize_filename, timeouts, RetryConfig};
use crate::Result;

static PROGRESS_REGEX: Lazy<Regex> = Lazy::new(|| Regex::new(r"(\d{1,3}(?:\.\d+)?)\s*%").unwrap());
static ACTIVE_OUTPUTS: Lazy<Mutex<HashMap<std::path::PathBuf, usize>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static FORMAT_INFO_CACHE: Lazy<FormatInfoCache> = Lazy::new(FormatInfoCache::new);
const FORMAT_INFO_CACHE_CAPACITY: usize = 50;

/// Matches yt-dlp fragment files (`.fNNN.<ext>`) to clean up after a download.
static FRAG_REGEX: Lazy<Regex> = Lazy::new(|| Regex::new(r"\.f\d+\.[A-Za-z0-9]+$").unwrap());

/// yt-dlp `--progress-template` for the download phase. Emits a stable, parseable
/// line: a marker followed by percent/downloaded/total/estimate/speed/eta joined
/// by `|||` (a delimiter that won't appear in yt-dlp's human-readable values).
const DL_MARK: &str = "@BTDL@";
// Emit raw byte counts (downloaded/total/estimate) — yt-dlp has no
// `_downloaded_bytes_str`, so we format bytes ourselves — plus the ready-made
// percent/speed/eta strings.
const DL_PROGRESS_TEMPLATE: &str = "download:@BTDL@%(progress._percent_str)s|||%(progress.downloaded_bytes)s|||%(progress.total_bytes)s|||%(progress.total_bytes_estimate)s|||%(progress._speed_str)s|||%(progress._eta_str)s";

/// Resolve ffmpeg using the same PATH that will be passed to yt-dlp.
fn ffmpeg_in_path(path: &std::ffi::OsStr) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    std::env::split_paths(path).find_map(|dir| {
        let candidate = dir.join(name);
        let metadata = std::fs::metadata(&candidate).ok()?;
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return None;
            }
        }
        if candidate.is_absolute() {
            Some(candidate)
        } else {
            Some(std::env::current_dir().ok()?.join(candidate))
        }
    })
}

fn add_ffmpeg_location(args: &mut Vec<String>, ffmpeg: &Path) {
    // The URL is the last argument. Keep options before it.
    let index = args.len().saturating_sub(1);
    args.splice(
        index..index,
        [
            "--ffmpeg-location".to_string(),
            ffmpeg.to_string_lossy().into_owned(),
        ],
    );
}

fn requires_ffmpeg(params: &DownloadParams) -> bool {
    params.format_id.contains('+')
        || params
            .format_id
            .split_whitespace()
            .any(|arg| arg == "--extract-audio")
        || (is_audio_ext(&params.ext) && params.format_id.contains("audio"))
}

/// Human-readable byte size, e.g. `12.3 MiB`.
fn human_bytes(n: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} {}", v as i64, UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Parse a `DL_PROGRESS_TEMPLATE` line into `(percent, detail)`.
/// `detail` is a compact "downloaded / total · speed · ETA eta" (omitting any
/// unknown parts). Returns `None` if the line isn't a progress line.
fn parse_dl_progress(line: &str) -> Option<(Option<String>, Option<String>)> {
    let rest = line.strip_prefix(DL_MARK)?;
    let f: Vec<&str> = rest.split("|||").collect();
    let clean = |s: Option<&&str>| {
        s.map(|v| v.trim())
            .filter(|v| !v.is_empty() && *v != "N/A" && *v != "NA")
            .map(str::to_string)
    };
    let num = |s: Option<&&str>| -> Option<f64> {
        clean(s)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|n| *n > 0.0)
    };
    let percent = clean(f.first());
    let downloaded = num(f.get(1));
    // Only show a total when yt-dlp reports an EXACT one (`total_bytes`). For
    // DASH/HLS it usually only has `total_bytes_estimate`, which it recomputes
    // from the variable bitrate every fragment — so it visibly jitters up and
    // down. Showing that as "X / Y" looks broken; we drop it and keep the
    // honest, monotonic "downloaded · speed · ETA" instead. (The progress *bar*
    // still uses yt-dlp's estimate-based percent, but it's clamped monotonic.)
    let total = num(f.get(2)); // exact total_bytes only; estimate is hidden
    let speed = clean(f.get(4));
    let eta = clean(f.get(5));

    let mut parts: Vec<String> = Vec::new();
    match (downloaded, total) {
        (Some(d), Some(t)) => parts.push(format!("{} / {}", human_bytes(d), human_bytes(t))),
        (Some(d), None) => parts.push(human_bytes(d)),
        (None, Some(t)) => parts.push(human_bytes(t)),
        (None, None) => {}
    }
    if let Some(s) = &speed {
        parts.push(s.clone());
    }
    if let Some(e) = &eta {
        parts.push(format!("ETA {e}"));
    }
    let detail = if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    };
    Some((percent, detail))
}

/// aria2c summary line (from `--summary-interval`), e.g.
/// `[#289f08 416KiB/614KiB(67%) CN:1 DL:1.3MiB ETA:6s]`. Captures
/// downloaded/total/percent; DL (speed) and ETA are pulled out separately since
/// ETA is absent on short/fast transfers.
static ARIA2C_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[#\S+\s+([\d.]+\w*B)/([\d.]+\w*B)\((\d+(?:\.\d+)?)%\)").unwrap());
static ARIA2C_DL: Lazy<Regex> = Lazy::new(|| Regex::new(r"DL:([\d.]+\w*B)").unwrap());
static ARIA2C_ETA: Lazy<Regex> = Lazy::new(|| Regex::new(r"ETA:(\w+)").unwrap());

/// Parse an aria2c summary line into `(percent, detail)`, mirroring
/// [`parse_dl_progress`]. yt-dlp's `--progress-template` doesn't fire while an
/// external downloader owns the transfer, so this is the only progress source
/// when aria2c is enabled.
fn parse_aria2c_progress(line: &str) -> Option<(Option<String>, Option<String>)> {
    let c = ARIA2C_REGEX.captures(line)?;
    let percent = format!("{}%", &c[3]);
    let mut parts = vec![format!("{} / {}", &c[1], &c[2])];
    if let Some(s) = ARIA2C_DL.captures(line) {
        parts.push(format!("{}/s", &s[1]));
    }
    if let Some(e) = ARIA2C_ETA.captures(line) {
        parts.push(format!("ETA {}", &e[1]));
    }
    Some((Some(percent), Some(parts.join(" · "))))
}

/// Extract the `-o` output path from a download arg list.
fn output_path_from_args(args: &[String]) -> Option<String> {
    args.iter()
        .position(|a| a == "-o")
        .and_then(|i| args.get(i + 1))
        .cloned()
}

struct ActiveOutputGuard(std::path::PathBuf);

impl ActiveOutputGuard {
    fn new(path: std::path::PathBuf) -> Self {
        *lock(&ACTIVE_OUTPUTS).entry(path.clone()).or_default() += 1;
        Self(path)
    }
}

impl Drop for ActiveOutputGuard {
    fn drop(&mut self) {
        let mut active = lock(&ACTIVE_OUTPUTS);
        if let Some(count) = active.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.0);
            }
        }
    }
}

/// Remove yt-dlp intermediate files left next to a finished download — the
/// separate `{stem}.fNNN.<ext>` video/audio streams (e.g. webm) plus `.part` /
/// `.ytdl` scratch files. The merged `output` file itself is never touched.
/// Conservative: only deletes files that match yt-dlp's own naming.
fn cleanup_intermediates(output: &str) {
    let out = std::path::Path::new(output);
    let (Some(dir), Some(final_name), Some(stem)) = (
        out.parent(),
        out.file_name().and_then(|s| s.to_str()),
        out.file_stem().and_then(|s| s.to_str()),
    ) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let active_sibling = lock(&ACTIVE_OUTPUTS).keys().any(|active| {
        active != out
            && active.parent() == Some(dir)
            && active.file_stem().and_then(|s| s.to_str()) == Some(stem)
    });
    if active_sibling {
        tracing::debug!(
            "Skipping intermediate cleanup for {output}: another format with the same title is active"
        );
        return;
    }
    let frag = &*FRAG_REGEX;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == final_name {
            continue;
        }
        // Only siblings sharing the output stem, matching a yt-dlp temp pattern.
        if !name.starts_with(stem) {
            continue;
        }
        let is_temp = frag.is_match(name)
            || name.ends_with(".part")
            // DASH/HLS per-fragment scratch files: `<name>.part-FragN`.
            || name.contains(".part-Frag")
            || name.ends_with(".ytdl")
            // aria2c's control file, e.g. `<name>.f401.mp4.part.aria2`, left
            // behind on cancel because it ends in `.aria2`, not `.part`.
            || name.ends_with(".aria2")
            || name.ends_with(".temp.mp4")
            || name.ends_with(".temp.mkv");
        if is_temp {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => tracing::info!("Removed leftover intermediate: {name}"),
                Err(e) => tracing::warn!("Failed to remove leftover {name}: {e}"),
            }
        }
    }
}

/// Remove every artifact of an ABORTED download: the yt-dlp intermediates
/// (`cleanup_intermediates`) plus the incomplete merged output itself. Only for
/// real cancels — never call this for a pause (it would delete resume data).
fn cleanup_all_artifacts(output: &str) {
    cleanup_intermediates(output);
    if std::path::Path::new(output).exists() {
        match std::fs::remove_file(output) {
            Ok(()) => tracing::info!("Removed cancelled output: {output}"),
            Err(e) => tracing::warn!("Failed to remove cancelled output {output}: {e}"),
        }
    }
}

/// Public wrapper over [`cleanup_all_artifacts`] for the UI's "delete file"
/// flows: removes the finished file AND any leftover yt-dlp partials/fragments
/// (`.part`, `.part-FragN`, `.fNNN.<ext>`, `.ytdl`, `.temp.*`). Safe to call on
/// a paused or incomplete download, where only the partials exist on disk.
pub fn cleanup_download_artifacts(output: &str) {
    cleanup_all_artifacts(output);
}

/// Remove only the yt-dlp/aria2c intermediates (`.part`, `.aria2`, fragments,
/// `.ytdl`, `.temp.*`), never the merged output file. Used at startup to sweep
/// leftovers from a download that was interrupted by the app closing mid-flight
/// — where the final file was never produced but the partials remain.
pub fn cleanup_partial_intermediates(output: &str) {
    cleanup_intermediates(output);
}

const MIN_FREE_SPACE_MB: f64 = 10.0;
const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const SENSITIVE_ARGS: [&str; 4] = [
    "--cookies",
    "--cookies-from-browser",
    "--exec",
    "--user-agent",
];

/// Parameters for a download (kept for resume).
#[derive(Debug, Clone)]
pub struct DownloadParams {
    pub url: String,
    pub format_id: String,
    pub title: String,
    pub ext: String,
    pub force_overwrite: bool,
    pub estimated_size_mb: Option<f64>,
    /// Per-invocation output directory override. `None` uses the persisted
    /// application setting; the CLI uses this so `--output` does not mutate it.
    pub download_dir: Option<String>,
    /// Optional subfolder (under the download dir) — used for playlists/batches
    /// to group files under the artist's name. Already sanitized.
    pub subfolder: Option<String>,
    /// Per-download subtitle choice made in the format dialog. `None` follows
    /// the global Settings (mode/languages/auto).
    pub subtitles: Option<SubtitleOverride>,
}

/// A per-download override of the global subtitle settings, picked in the
/// format dialog for one specific video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleOverride {
    /// "off" | "embed" | "file" | "both"
    pub mode: String,
    /// Comma-separated language codes (`--sub-langs`).
    pub langs: String,
    /// Also fetch auto-generated captions.
    pub auto: bool,
}

/// One selectable format row (`videos`/`audios` entries).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatOption {
    pub id: String,
    pub label: String,
    pub ext: String,
    pub size: String,
    pub size_val: f64,
    #[serde(default)]
    pub video_size_val: Option<f64>,
    #[serde(default)]
    pub size_exact: bool,
    pub codec: String,
    #[serde(default)]
    pub acodec: String,
    pub kind: String, // "video" | "audio"
    pub resolution: i64,
    pub fps: i64,
    pub quality: f64,
}

/// Parsed metadata for the format-selection UI (`_parse_formats` output).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedInfo {
    pub id: Option<String>,
    pub title: String,
    pub url: String,
    pub thumbnail: Option<String>,
    pub uploader: String,
    pub duration: f64,
    pub videos: Vec<FormatOption>,
    pub audios: Vec<FormatOption>,
    /// Manually-authored subtitle languages this video offers (sorted).
    #[serde(default)]
    pub subs: Vec<String>,
    /// True when auto-generated captions are available too.
    #[serde(default)]
    pub has_auto_subs: bool,
}

/// Bounded, process-local LRU cache for format metadata. It is intentionally
/// never persisted; restarting the app refreshes the source's available formats.
struct FormatInfoCache {
    entries: Mutex<(HashMap<u64, ParsedInfo>, VecDeque<u64>)>,
}

impl FormatInfoCache {
    fn new() -> Self {
        Self {
            entries: Mutex::new((HashMap::new(), VecDeque::new())),
        }
    }

    fn get(&self, key: u64) -> Option<ParsedInfo> {
        let mut entries = lock(&self.entries);
        let info = entries.0.get(&key)?.clone();
        entries.1.retain(|entry| *entry != key);
        entries.1.push_back(key);
        Some(info)
    }

    fn set(&self, key: u64, info: ParsedInfo) {
        let mut entries = lock(&self.entries);
        entries.0.insert(key, info);
        entries.1.retain(|entry| *entry != key);
        entries.1.push_back(key);
        while entries.1.len() > FORMAT_INFO_CACHE_CAPACITY {
            if let Some(oldest) = entries.1.pop_front() {
                entries.0.remove(&oldest);
            }
        }
    }
}

fn format_info_cache_key(url: &str, args: &[String], env: &HashMap<String, String>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    args.hash(&mut hasher);
    let mut env: Vec<_> = env.iter().collect();
    env.sort_unstable_by(|a, b| a.0.cmp(b.0));
    env.hash(&mut hasher);
    hasher.finish()
}

/// Redact sensitive argument values for logging (`_redact_command`).
pub fn redact_command(cmd: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(cmd.len());
    let mut hide_next = false;
    for arg in cmd {
        if hide_next {
            out.push("<redacted>".to_string());
            hide_next = false;
            continue;
        }
        out.push(arg.clone());
        if SENSITIVE_ARGS.contains(&arg.as_str()) {
            hide_next = true;
        }
    }
    out
}

// =============================================================================
// PURE COMMAND BUILDERS
// =============================================================================

/// `--print` template for [`build_resolve_args`]: concrete format id, real
/// video/audio codecs, height, fps, and total (summed) filesize, joined by `|||`.
const RESOLVE_TEMPLATE: &str =
    "%(format_id)s|||%(vcodec)s|||%(acodec)s|||%(height)s|||%(fps)s|||%(filesize,filesize_approx)s";

/// The real download plan for a selector, as resolved by yt-dlp's own format
/// selection (`--simulate --print`). Concrete format ids + actual codecs and
/// summed size, so the UI can show — and the download can pin — exactly what
/// will land on disk (no more "dialog says H.264, file is AV1").
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPlan {
    pub format_id: String, // concrete merged ids, e.g. "299+258"
    pub vcodec: String,
    pub acodec: String,
    pub height: i64,
    pub fps: i64,
    pub size_mb: f64, // 0.0 if unknown
}

/// Build the args that ask yt-dlp to *simulate* `selector` and print the real
/// plan (no download). Pure/testable, mirroring [`build_metadata_args`].
pub fn build_resolve_args(
    common_args: &[String],
    url: &str,
    selector: &str,
    is_youtube: bool,
) -> Vec<String> {
    let mut cmd = vec![
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "--simulate".to_string(),
        "--ignore-no-formats-error".to_string(),
        "-f".to_string(),
        selector.to_string(),
        "--print".to_string(),
        RESOLVE_TEMPLATE.to_string(),
    ];
    if is_youtube {
        cmd.push("--extractor-args".into());
        cmd.push("youtube:player_skip=configs".into());
    }
    cmd.extend_from_slice(common_args);
    cmd.push(url.to_string());
    cmd
}

/// Parse one `RESOLVE_TEMPLATE` line into a [`ResolvedPlan`]. Returns `None` if
/// the line is malformed or carries no concrete format id.
pub fn parse_resolve_line(line: &str) -> Option<ResolvedPlan> {
    let f: Vec<&str> = line.trim().split("|||").collect();
    if f.len() < 6 {
        return None;
    }
    fn clean(s: &str) -> &str {
        let t = s.trim();
        if t.is_empty() || t == "NA" || t == "N/A" || t == "none" {
            ""
        } else {
            t
        }
    }
    let format_id = clean(f[0]).to_string();
    if format_id.is_empty() {
        return None;
    }
    let size_mb = clean(f[5])
        .parse::<f64>()
        .ok()
        .filter(|b| *b > 0.0)
        .map(|b| b / 1024.0 / 1024.0)
        .unwrap_or(0.0);
    Some(ResolvedPlan {
        format_id,
        vcodec: clean(f[1]).to_string(),
        acodec: clean(f[2]).to_string(),
        height: clean(f[3]).parse::<i64>().unwrap_or(0),
        fps: clean(f[4]).parse::<f64>().unwrap_or(0.0) as i64,
        size_mb,
    })
}

/// Build the metadata command args (without the binary). `is_youtube` enables
/// the YouTube-specific extractor args.
///
/// We DON'T force `player_client`: yt-dlp's default client selection is tuned by
/// its maintainers to be the richest and most resistant to YouTube's "Sign in to
/// confirm you're not a bot" block. Forcing `web` made the app bot-blocked far
/// more often (empty format list). Listing and download both use the default, so
/// the picked format ids always resolve at download time.
pub fn build_metadata_args(common_args: &[String], url: &str, is_youtube: bool) -> Vec<String> {
    let mut cmd = vec![
        "--dump-single-json".to_string(),
        "--no-warnings".to_string(),
        "--ignore-no-formats-error".to_string(),
    ];
    if is_youtube {
        // Skip the extra player-config request (faster); does not change which
        // formats/client yt-dlp selects.
        cmd.push("--extractor-args".into());
        cmd.push("youtube:player_skip=configs".into());
    }
    cmd.extend_from_slice(common_args);
    cmd.push(url.to_string());
    cmd
}

/// Build the full download command args (without the binary), mirroring
/// `start_download`. Pure: takes a config snapshot, `has_ffmpeg` and
/// `has_aria2c` (whether the aria2c binary is available on this system).
pub fn build_download_args(
    cfg: &ConfigManager,
    params: &DownloadParams,
    download_dir: &str,
    has_ffmpeg: bool,
    has_aria2c: bool,
) -> Vec<String> {
    let mut safe_title = sanitize_filename(&params.title, 200);
    if safe_title.is_empty() {
        safe_title = format!("video_{}", params.format_id);
    }

    // Optional artist subfolder (playlists/batches). yt-dlp creates the dir.
    let out_dir = match params.subfolder.as_deref() {
        Some(sub) if !sub.is_empty() => format!("{download_dir}/{sub}"),
        _ => download_dir.to_string(),
    };

    let fragments = {
        let v = cfg.get_i64("concurrent_fragments");
        if v > 0 {
            v
        } else {
            4
        }
    };

    let mut cmd = vec![
        "--no-warnings".to_string(),
        "--newline".to_string(),
        "--no-playlist".to_string(),
        "--ignore-config".to_string(),
        // A failed transfer or postprocessor must not be reported as success.
        "--continue".to_string(),
        "--retries".to_string(),
        "15".to_string(),
        "--fragment-retries".to_string(),
        "20".to_string(),
        "--file-access-retries".to_string(),
        "5".to_string(),
        "--retry-sleep".to_string(),
        "http:exp=1:20".to_string(),
        "--retry-sleep".to_string(),
        "fragment:exp=1:20".to_string(),
        // Never silently produce a file with missing DASH/HLS fragments.
        "--abort-on-unavailable-fragments".to_string(),
        "--concurrent-fragments".to_string(),
        fragments.to_string(),
        // Download progress: emit structured fields (percent/downloaded/total/
        // speed/eta) parsed in process_line for the row's detail line.
        "--progress-template".to_string(),
        DL_PROGRESS_TEMPLATE.to_string(),
        "--progress-template".to_string(),
        "postprocess:[postprocess] %(progress._percent_str)s".to_string(),
        "-o".to_string(),
        format!("{out_dir}/{safe_title}.{}", params.ext),
    ];
    cmd.extend(cfg.get_yt_dlp_common_args());

    // External downloader: aria2c splits each file into parallel connections,
    // which is much faster than a single stream on per-connection-throttled
    // CDNs, and resumes cleanly. Opt-in (default on) and only when aria2c is
    // actually installed — otherwise yt-dlp errors out. `--summary-interval=1`
    // makes aria2c print a newline-terminated progress line every second: while
    // it owns the transfer yt-dlp's own `--progress-template` stays silent, so
    // that summary line (parsed in process_line) is what keeps the row's bar
    // moving. `--rate-limit` is mapped to aria2c's own throttle below.
    if has_aria2c && cfg.get_bool("use_aria2c") {
        cmd.push("--downloader".into());
        cmd.push("aria2c".into());
        cmd.push("--downloader-args".into());
        cmd.push("aria2c:-x8 -s8 -k1M --summary-interval=1 --max-tries=10 --retry-wait=2 --connect-timeout=15 --timeout=30".into());
    }

    // No forced `player_client`: download uses yt-dlp's default client, the same
    // selection metadata listing used, so the picked ids resolve correctly while
    // staying resistant to YouTube's bot block. (See build_metadata_args.)
    // Browser/file cookies (the fix for the bot block) are already injected via
    // get_yt_dlp_common_args() above.

    let rate_limit = cfg.get_i64("rate_limit");
    if rate_limit > 0 {
        cmd.push("--rate-limit".into());
        cmd.push(format!("{rate_limit}K"));
    }

    let pp_cmd = cfg.get_string("post_process_cmd");
    let pp_cmd = pp_cmd.trim();
    if !pp_cmd.is_empty() {
        cmd.push("--exec".into());
        cmd.push(pp_cmd.to_string());
    }

    if cfg.get_bool("add_metadata") && has_ffmpeg {
        cmd.push("--embed-metadata".into());
    }
    // Subtitles: the format dialog's per-video choice wins; otherwise the
    // global Settings apply.
    let sub_flags = match &params.subtitles {
        Some(o) => subtitle_args(&o.mode, &o.langs, o.auto, has_ffmpeg),
        None => subtitle_args(
            &cfg.get_string("subtitle_mode"),
            &cfg.get_string("subtitle_langs"),
            cfg.get_bool("subtitle_auto"),
            has_ffmpeg,
        ),
    };
    cmd.extend(sub_flags);
    cmd.extend(sponsorblock_args(
        &cfg.get_string("sponsorblock_mode"),
        &cfg.get_string("sponsorblock_cats"),
        has_ffmpeg,
    ));
    if params.force_overwrite {
        cmd.push("--force-overwrites".into());
    }

    // Format logic: the format id may carry extra flags.
    let mut parts = params.format_id.split_whitespace();
    let actual_format = parts.next().unwrap_or("").to_string();
    let extra: Vec<String> = parts.map(str::to_string).collect();

    let is_audio_conversion = is_audio_ext(&params.ext) && actual_format.contains("audio");

    if is_audio_conversion {
        cmd.push("-f".into());
        cmd.push(actual_format);
        cmd.extend(extra.iter().cloned());
        if !extra.iter().any(|f| f == "--extract-audio") {
            cmd.push("--extract-audio".into());
        }
        if !extra.iter().any(|f| f == "--audio-format") {
            cmd.push("--audio-format".into());
            cmd.push(params.ext.clone());
        }
        if !extra.iter().any(|f| f == "--audio-quality") {
            cmd.push("--audio-quality".into());
            cmd.push("0".into());
        }
        // Embed the cover art (album thumbnail) into the audio whenever the
        // container supports it. Convert it to jpg first so embedding always
        // succeeds — otherwise yt-dlp leaves the raw webp/png sitting in the
        // download folder. WAV has no cover-art support, so skip it there.
        if has_ffmpeg && supports_cover_art(&params.ext) {
            if !extra.iter().any(|f| f == "--embed-thumbnail") {
                cmd.push("--embed-thumbnail".into());
            }
            if !extra.iter().any(|f| f == "--convert-thumbnails") {
                cmd.push("--convert-thumbnails".into());
                cmd.push("jpg".into());
            }
        }
    } else {
        cmd.push("-f".into());
        if !actual_format.contains("+bestaudio") && !actual_format.contains('/') {
            cmd.push(format!("{actual_format}+bestaudio/best"));
        } else {
            cmd.push(actual_format);
        }
        cmd.extend(extra.iter().cloned());
        cmd.push("--merge-output-format".into());
        cmd.push(params.ext.clone());
    }

    cmd.push(params.url.clone());
    cmd
}

/// Normalize a comma list of subtitle languages ("pt, en ,, es" → "pt,en,es").
/// Falls back to a sensible default when nothing usable is given.
fn sanitize_sub_langs(langs: &str) -> String {
    let cleaned: Vec<&str> = langs
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        "en,pt,es".to_string()
    } else {
        cleaned.join(",")
    }
}

/// yt-dlp subtitle flags for the chosen mode/languages. Pure and testable.
/// `mode`: "off" | "embed" | "file" | "both". Without ffmpeg, an embed request
/// degrades to writing a sidecar file so subtitles are never silently lost.
fn subtitle_args(mode: &str, langs: &str, auto: bool, has_ffmpeg: bool) -> Vec<String> {
    if !matches!(mode, "embed" | "file" | "both") {
        return Vec::new();
    }
    let mut embed = matches!(mode, "embed" | "both");
    let mut file = matches!(mode, "file" | "both");
    if embed && !has_ffmpeg {
        embed = false;
        file = true;
    }
    let mut out = vec!["--sub-langs".to_string(), sanitize_sub_langs(langs)];
    if file {
        out.push("--write-sub".to_string());
    }
    if auto {
        out.push("--write-auto-sub".to_string());
    }
    if embed {
        out.push("--embed-subs".to_string());
    }
    out
}

/// SponsorBlock categories yt-dlp understands. The configured list is filtered
/// against this allowlist so a malformed config can't inject arbitrary args.
const SPONSORBLOCK_CATS: &[&str] = &[
    "sponsor",
    "selfpromo",
    "interaction",
    "intro",
    "outro",
    "preview",
    "filler",
    "music_offtopic",
    "poi_highlight",
];

/// Keep only known categories; fall back to a sensible default if none remain.
fn sanitize_sponsorblock_cats(cats: &str) -> String {
    let picked: Vec<&str> = cats
        .split(',')
        .map(str::trim)
        .filter(|c| SPONSORBLOCK_CATS.contains(c))
        .collect();
    if picked.is_empty() {
        "sponsor,selfpromo,interaction".to_string()
    } else {
        picked.join(",")
    }
}

/// Build yt-dlp SponsorBlock args. `mark` adds chapter markers (non-destructive);
/// `remove` cuts the segments out of the file. Both rewrite the container, so
/// without ffmpeg the feature is a no-op.
fn sponsorblock_args(mode: &str, cats: &str, has_ffmpeg: bool) -> Vec<String> {
    if !has_ffmpeg {
        return Vec::new();
    }
    let flag = match mode {
        "mark" => "--sponsorblock-mark",
        "remove" => "--sponsorblock-remove",
        _ => return Vec::new(),
    };
    vec![flag.to_string(), sanitize_sponsorblock_cats(cats)]
}

/// Audio output extensions that take yt-dlp's `--extract-audio` path.
fn is_audio_ext(ext: &str) -> bool {
    matches!(ext, "mp3" | "m4a" | "wav" | "flac" | "opus" | "aac" | "ogg")
}

/// Audio containers that can carry embedded cover art (album thumbnail).
/// WAV is intentionally excluded — it has no standard tag for cover images.
fn supports_cover_art(ext: &str) -> bool {
    matches!(ext, "mp3" | "m4a" | "flac" | "opus" | "aac" | "ogg")
}

/// yt-dlp `vcodec` prefix for a parsed codec string, so a fallback selector can
/// stay in the codec family the user actually saw (H.264/VP9/AV1). Returns
/// `None` for unknown codecs (no codec constraint added).
fn vcodec_prefix(codec: &str) -> Option<&'static str> {
    let c = codec.to_lowercase();
    if c.contains("avc") || c.contains("h264") {
        Some("avc")
    } else if c.contains("vp9") || c.contains("vp09") {
        Some("vp")
    } else if c.contains("av01") || c.contains("av1") {
        Some("av01")
    } else {
        None
    }
}

/// Build a height-aware download selector for a chosen *video* format id.
///
/// A plain `id+bestaudio/best` selector silently falls back to `best` (often the
/// ~360p progressive format 18) whenever the exact id isn't downloadable with
/// the active client — so picking "1080p" can yield a 360p file. Worse, a plain
/// `bestvideo[height<=h]` fallback lets yt-dlp pick the most efficient codec
/// (usually AV1), so picking an "H.264 1080p" row could yield an AV1 file.
///
/// This keeps BOTH the chosen resolution and codec on fallback: exact id first,
/// then the best same-codec stream at or below the chosen height, then any
/// stream at that height, only then any best.
///
/// Composite selectors (the virtual MKV/best entries, anything already carrying
/// `+` or `/`) and empty ids are returned unchanged.
pub fn video_selector(format_id: &str, height: i64, codec: &str) -> String {
    if format_id.is_empty() || format_id.contains('+') || format_id.contains('/') {
        return format_id.to_string();
    }
    if height <= 0 {
        return format!("{format_id}+bestaudio/best");
    }
    // Codec-constrained fallbacks come first so the downloaded file matches the
    // codec shown in the dialog; generic height fallbacks remain as a last resort.
    let mut chain = format!("{format_id}+bestaudio");
    if let Some(vc) = vcodec_prefix(codec) {
        chain.push_str(&format!(
            "/bestvideo[height<={h}][vcodec^={vc}]+bestaudio\
             /best[height<={h}][vcodec^={vc}]",
            h = height
        ));
    }
    chain.push_str(&format!(
        "/bestvideo[height<={h}]+bestaudio/best[height<={h}]/best",
        h = height
    ));
    chain
}

/// Build a video selector that prefers a specific audio format and keeps that
/// audio codec on fallback when yt-dlp can no longer resolve the exact ids.
pub fn video_selector_with_audio(
    format_id: &str,
    height: i64,
    video_codec: &str,
    audio_format_id: &str,
    audio_codec: &str,
) -> String {
    if format_id.is_empty()
        || audio_format_id.is_empty()
        || format_id.contains('+')
        || format_id.contains('/')
        || audio_format_id.contains('+')
        || audio_format_id.contains('/')
    {
        return video_selector(format_id, height, video_codec);
    }

    let mut chain = format!("{format_id}+{audio_format_id}");
    if height <= 0 {
        return chain;
    }

    let height_filter = format!("[height<={height}]");
    let video_filter = vcodec_prefix(video_codec)
        .map(|codec| format!("[vcodec^={codec}]"))
        .unwrap_or_default();
    let audio_filter = acodec_prefix(audio_codec)
        .map(|codec| format!("[acodec^={codec}]"))
        .unwrap_or_default();
    chain.push_str(&format!(
        "/bestvideo{height_filter}{video_filter}+bestaudio{audio_filter}"
    ));
    chain.push_str(&format!(
        "/bestvideo{height_filter}+bestaudio{audio_filter}"
    ));
    chain.push_str(&format!("/best{height_filter}{video_filter}{audio_filter}"));
    chain.push_str(&format!("/best{height_filter}{audio_filter}"));
    chain
}

fn acodec_prefix(codec: &str) -> Option<&'static str> {
    let codec = codec.to_lowercase();
    if codec.starts_with("mp4a") || codec.contains("aac") {
        Some("mp4a")
    } else if codec.contains("opus") {
        Some("opus")
    } else if codec.contains("vorbis") {
        Some("vorbis")
    } else if codec.contains("flac") {
        Some("flac")
    } else if codec.contains("mp3") {
        Some("mp3")
    } else if codec.contains("eac3") {
        Some("ec-3")
    } else if codec.contains("ac3") {
        Some("ac-3")
    } else {
        None
    }
}

// =============================================================================
// FORMAT PARSING
// =============================================================================

/// Size of one format in MiB plus whether it is exact. Prefer yt-dlp's explicit
/// size fields; deriving size from bitrate can be wildly inaccurate for VBR
/// streams, so unknown sizes stay unknown instead of misleading the user.
fn extract_size_mb(f: &Value, _duration: f64) -> (f64, bool) {
    if let Some(fs) = f
        .get("filesize")
        .and_then(Value::as_f64)
        .filter(|n| *n > 0.0)
    {
        (fs / 1024.0 / 1024.0, true)
    } else if let Some(fs) = f
        .get("filesize_approx")
        .and_then(Value::as_f64)
        .filter(|n| *n > 0.0)
    {
        (fs / 1024.0 / 1024.0, false)
    } else {
        (0.0, false)
    }
}

/// Format a size for display, prefixing `~` when the size is an estimate.
fn size_label(mb: f64, exact: bool) -> String {
    if mb <= 0.0 {
        "? MB".to_string()
    } else if exact {
        format!("{mb:.1} MB")
    } else {
        format!("~{mb:.0} MB")
    }
}

/// Largest audio-only track that gets merged into a video-only download, as
/// `(size_mb, is_exact)`. Returns `(0.0, false)` if none/unknown.
fn best_audio_size_mb(info: &Value, duration: f64) -> (f64, bool) {
    let Some(formats) = info.get("formats").and_then(Value::as_array) else {
        return (0.0, false);
    };
    formats
        .iter()
        .filter(|f| {
            let v = f.get("vcodec").and_then(Value::as_str);
            let a = f.get("acodec").and_then(Value::as_str);
            matches!(v, None | Some("none")) && !matches!(a, None | Some("none"))
        })
        .map(|f| extract_size_mb(f, duration))
        .filter(|(mb, _)| *mb > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .unwrap_or((0.0, false))
}

/// Parse raw yt-dlp `--dump-single-json` into a clean structure (`_parse_formats`).
pub fn parse_formats(info: &Value) -> ParsedInfo {
    let duration = info.get("duration").and_then(Value::as_f64).unwrap_or(0.0);

    // Video-only (DASH) formats are downloaded merged with the best audio track,
    // so their on-disk size = video size + audio size. Pre-scan the best audio
    // size and add it to those rows; otherwise the displayed size (video only)
    // never matches the final file.
    let best_audio_mb = best_audio_size_mb(info, duration);

    let mut videos: Vec<FormatOption> = Vec::new();
    let mut audios: Vec<FormatOption> = Vec::new();

    if let Some(formats) = info.get("formats").and_then(Value::as_array) {
        for f in formats {
            let note = f.get("format_note").and_then(Value::as_str).unwrap_or("");
            if note.contains("storyboard") {
                continue;
            }
            let fmt_id = f.get("format_id").map(value_to_string).unwrap_or_default();
            let ext = f
                .get("ext")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let vcodec = f.get("vcodec").and_then(Value::as_str);
            let acodec = f.get("acodec").and_then(Value::as_str);

            // Size calculation — keep the exact/estimate distinction so the UI
            // can show "~" for bitrate-derived guesses (which overshoot).
            let (size_mb, size_exact) = extract_size_mb(f, duration);
            let size_str = size_label(size_mb, size_exact);

            let is_audio_only =
                matches!(vcodec, None | Some("none")) && !matches!(acodec, None | Some("none"));
            let height = f.get("height").and_then(Value::as_i64);
            let is_video =
                height.map(|h| h > 0).unwrap_or(false) || !matches!(vcodec, None | Some("none"));

            if is_audio_only {
                let abr = f.get("abr").and_then(Value::as_f64).unwrap_or(0.0);
                let codec = acodec
                    .unwrap_or("")
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .to_string();
                audios.push(FormatOption {
                    id: fmt_id,
                    label: format!("Audio {} - {}kbps", ext.to_uppercase(), abr as i64),
                    ext,
                    size: size_str,
                    size_val: size_mb,
                    video_size_val: None,
                    size_exact,
                    codec,
                    acodec: acodec.unwrap_or("").to_string(),
                    kind: "audio".into(),
                    resolution: 0,
                    fps: 0,
                    quality: abr,
                });
            } else if is_video {
                let h = height.unwrap_or(0);
                // Video-only (DASH) rows merge with best audio on download, so
                // report video size + audio size to match the final file.
                let is_video_only = matches!(acodec, None | Some("none"));
                let (total_mb, total_exact) = if is_video_only {
                    // Merged size is exact only if BOTH parts were exact.
                    (size_mb + best_audio_mb.0, size_exact && best_audio_mb.1)
                } else {
                    (size_mb, size_exact)
                };
                let total_str = size_label(total_mb, total_exact);
                let fps = f.get("fps").and_then(Value::as_f64).unwrap_or(0.0);
                let mut label = format!("{h}p");
                if fps > 30.0 {
                    label.push_str(&format!(" {}fps", fps as i64));
                }
                label.push_str(&format!(" ({ext})"));
                let vc = vcodec.unwrap_or("").to_lowercase();
                if vc.contains("av01") {
                    label.push_str(" [AV1]");
                } else if vc.contains("vp9") {
                    label.push_str(" [VP9]");
                } else if vc.contains("avc1") || vc.contains("h264") {
                    label.push_str(" [H.264]");
                }
                if f.get("dynamic_range").and_then(Value::as_str) == Some("HDR") {
                    label.push_str(" HDR");
                }
                let codec = vcodec
                    .unwrap_or("")
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .to_string();
                videos.push(FormatOption {
                    id: fmt_id,
                    label,
                    ext,
                    size: total_str,
                    size_val: total_mb,
                    video_size_val: is_video_only.then_some(size_mb),
                    size_exact,
                    codec,
                    acodec: acodec.unwrap_or("").to_string(),
                    kind: "video".into(),
                    resolution: h,
                    fps: fps as i64,
                    quality: 0.0,
                });
            }
        }
    }

    use std::cmp::Reverse;
    // Collapse to a single clean entry per resolution. The full DASH ladder
    // exposes every height in 3 codecs (H.264/VP9/AV1) and several bitrates,
    // which floods the picker; show one row per resolution, preferring the most
    // compatible codec, then highest fps, then best quality.
    videos = collapse_by_resolution(videos);
    dedupe(&mut audios);
    audios.sort_by_key(|a| Reverse((ord(a.quality), ord(a.size_val))));

    if videos.is_empty() && audios.is_empty() {
        videos.push(FormatOption {
            id: "best".into(),
            label: "Best Available Quality".into(),
            ext: "mp4".into(),
            size: "? MB".into(),
            size_val: 0.0,
            video_size_val: None,
            size_exact: false,
            codec: "unknown".into(),
            acodec: String::new(),
            kind: "video".into(),
            resolution: 0,
            fps: 0,
            quality: 0.0,
        });
    }

    inject_virtual_options(&mut videos, &mut audios);

    ParsedInfo {
        id: info.get("id").and_then(Value::as_str).map(str::to_string),
        title: info
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Untitled")
            .to_string(),
        url: info
            .get("webpage_url")
            .or_else(|| info.get("url"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        thumbnail: info
            .get("thumbnail")
            .and_then(Value::as_str)
            .map(str::to_string),
        uploader: info
            .get("uploader")
            .or_else(|| info.get("channel"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        duration,
        videos,
        audios,
        subs: {
            // Manually-authored tracks only — automatic_captions lists every
            // machine-translatable target (hundreds), so it's just a boolean.
            let mut langs: Vec<String> = info
                .get("subtitles")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            langs.sort();
            langs
        },
        has_auto_subs: info
            .get("automatic_captions")
            .and_then(Value::as_object)
            .map(|m| !m.is_empty())
            .unwrap_or(false),
    }
}

fn inject_virtual_options(videos: &mut Vec<FormatOption>, audios: &mut Vec<FormatOption>) {
    // The MKV shortcut is specifically AV1 + Opus. Only show it when yt-dlp
    // exposed both separate streams, so the selector cannot silently fall back
    // to a different codec.
    let best_av1 = videos
        .iter()
        .filter(|v| v.resolution > 0 && v.video_size_val.is_some() && is_av1_codec(&v.codec))
        .max_by_key(|v| v.resolution)
        .cloned();
    let best_opus = audios
        .iter()
        .filter(|a| a.kind == "audio" && a.codec.to_lowercase().contains("opus"))
        .max_by(|a, b| a.size_val.total_cmp(&b.size_val))
        .cloned();
    if let (Some(av1), Some(opus)) = (best_av1, best_opus) {
        let mut mkv = av1.clone();
        mkv.id = "bestvideo[vcodec^=av01]+bestaudio[acodec^=opus]".into();
        mkv.label = format!("MKV - AV1 + Opus ({}p)", av1.resolution);
        mkv.ext = FileExt::Mkv.as_value().into();
        mkv.codec = "mkv_merge".into();
        mkv.acodec = "opus".into();
        mkv.size_val = av1
            .video_size_val
            .filter(|size| *size > 0.0 && opus.size_val > 0.0)
            .map(|size| size + opus.size_val)
            .unwrap_or(0.0);
        mkv.video_size_val = None;
        mkv.size_exact = mkv.size_val > 0.0 && av1.size_exact && opus.size_exact;
        mkv.size = size_label(mkv.size_val, mkv.size_exact);
        videos.insert(0, mkv);
    }
    // Audio tab strategy:
    // - When the source exposes real audio-only streams, keep them as-is and just
    //   prepend a single MP3 conversion shortcut on top.
    // - When there's no separate audio track (muxed-only sources), there's nothing
    //   to list, so we offer the full extraction set (MP3/M4A/Opus/AAC/FLAC/WAV).
    //   The GUI detects this case (all rows are virtual converts) and shows a note.
    if audios.is_empty() {
        if !videos.is_empty() {
            *audios = audio_convert_options();
        }
    } else if let Some(mp3) = audio_convert_options().into_iter().next() {
        audios.insert(0, mp3);
    }
}

fn is_av1_codec(codec: &str) -> bool {
    let codec = codec.to_lowercase();
    codec.contains("av01") || codec.contains("av1")
}

/// Virtual "extract & convert audio" rows. MP3 prefers the best native Opus
/// stream as its source, then yt-dlp converts it to MP3 at maximum quality.
fn audio_convert_options() -> Vec<FormatOption> {
    const TARGETS: [(&str, &str); 6] = [
        ("MP3", "mp3"),
        ("M4A", "m4a"),
        ("Opus", "opus"),
        ("AAC", "aac"),
        ("FLAC", "flac"),
        ("WAV", "wav"),
    ];
    TARGETS
        .iter()
        .enumerate()
        .map(|(i, (name, ext))| FormatOption {
            id: if *ext == "mp3" {
                "bestaudio[acodec^=opus]/bestaudio/best".into()
            } else {
                "bestaudio/best".into()
            },
            label: format!("Audio {name} (Convert)"),
            ext: (*ext).into(),
            size: "? MB".into(),
            size_val: 0.0,
            video_size_val: None,
            size_exact: false,
            codec: format!("{ext}_convert"),
            acodec: String::new(),
            kind: "audio".into(),
            resolution: 0,
            fps: 0,
            // Descending so they keep this order above the real streams.
            quality: 999.0 - i as f64,
        })
        .collect()
}

fn dedupe(items: &mut Vec<FormatOption>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert((i.label.clone(), i.ext.clone(), i.size_val as i64)));
}

/// Codec compatibility rank (lower = preferred). H.264/avc plays everywhere, so
/// it's the safe default for a downloader; VP9 and AV1 are smaller but less
/// universally supported by players/editors.
fn codec_rank(codec: &str) -> i64 {
    let c = codec.to_lowercase();
    if c.contains("avc") || c.contains("h264") {
        0
    } else if c.contains("vp9") || c.contains("vp09") {
        1
    } else if c.contains("av01") || c.contains("av1") {
        2
    } else {
        3
    }
}

/// Keep one representative format per (resolution, codec family) — so each
/// resolution can expose its H.264 / VP9 / AV1 variants (different codecs and
/// extensions) instead of collapsing to a single H.264/mp4 row. Within a group
/// keep the highest fps, then best quality (bitrate/size). Result is sorted by
/// resolution (desc), then codec preference (H.264 → VP9 → AV1), then fps.
fn collapse_by_resolution(videos: Vec<FormatOption>) -> Vec<FormatOption> {
    use std::cmp::Reverse;
    use std::collections::HashMap;
    // Key: (height, codec family). The full DASH ladder still has several
    // bitrates per (height, codec); this picks the best representative of each.
    let mut best: HashMap<(i64, i64), FormatOption> = HashMap::new();
    for v in videos {
        let key = (v.resolution, codec_rank(&v.codec));
        let cand = (Reverse(v.fps), Reverse(ord(v.size_val)));
        match best.get(&key) {
            Some(cur) => {
                let curr = (Reverse(cur.fps), Reverse(ord(cur.size_val)));
                if cand < curr {
                    best.insert(key, v);
                }
            }
            None => {
                best.insert(key, v);
            }
        }
    }
    let mut out: Vec<FormatOption> = best.into_values().collect();
    out.sort_by_key(|v| (Reverse(v.resolution), codec_rank(&v.codec), Reverse(v.fps)));
    out
}

fn ord(v: f64) -> i64 {
    (v * 1000.0) as i64
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Map the last yt-dlp log lines to an error category (`_analyze_error`).
pub fn analyze_error(log_lines: &VecDeque<String>) -> StatusCode {
    let full = log_lines
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    if full.contains("ffmpeg") {
        StatusCode::FfmpegError
    } else if full.contains("private video") {
        StatusCode::PrivateError
    } else if crate::diagnostics::is_youtube_block_error(&full) {
        // YouTube bot check — distinct from DRM so the UI can point the user at
        // the cookies setting. Must be tested before the generic "sign" rule
        // below (this message also contains "sign").
        StatusCode::BotBlocked
    } else if crate::diagnostics::is_format_unavailable_error(&full) {
        StatusCode::FormatUnavailable
    } else if full.contains("drm")
        || full.contains("geo")
        || full.contains("sign")
        || full.contains("copyright")
    {
        StatusCode::DrmError
    } else if crate::diagnostics::is_network_error(&full) {
        StatusCode::NetworkError
    } else if full.contains("space") {
        StatusCode::DiskSpaceError
    } else {
        StatusCode::UnknownError
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFailure {
    pub status: StatusCode,
    pub detail: String,
}

// =============================================================================
// DOWNLOADER
// =============================================================================

#[derive(Default)]
struct DlState {
    is_cancelled: AtomicBool,
    is_paused: AtomicBool,
}

pub struct VideoDownloader {
    binary_path: String,
    env: HashMap<String, String>,
    state: Arc<DlState>,
    last_params: Mutex<Option<DownloadParams>>,
}

impl VideoDownloader {
    pub fn new() -> Result<Self> {
        let (binary_path, env) = {
            // Read lock now suffices — get_env_with_bin_path takes &self (OnceLock
            // cache), so concurrent task starts don't serialize on a write lock.
            let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
            (cfg.get_yt_dlp_path()?, cfg.get_env_with_bin_path())
        };
        Ok(Self {
            binary_path,
            env,
            state: Arc::new(DlState::default()),
            last_params: Mutex::new(None),
        })
    }

    /// Fetch metadata with auto-retry; returns `None` after all retries fail.
    pub fn fetch_video_info(&self, url: &str) -> Option<ParsedInfo> {
        self.fetch_video_info_checked(url).ok()
    }

    /// Like [`fetch_video_info`] but distinguishes the failure cause so the UI can
    /// react — notably [`StatusCode::BotBlocked`] (suggest enabling cookies).
    pub fn fetch_video_info_checked(
        &self,
        url: &str,
    ) -> std::result::Result<ParsedInfo, DownloadFailure> {
        let is_yt = is_youtube_url(url);
        // Cookies (browser/file) are included via get_yt_dlp_common_args().
        let common = {
            let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
            cfg.get_yt_dlp_common_args()
        };
        let args = build_metadata_args(&common, url, is_yt);
        let cache_key = format_info_cache_key(url, &args, &self.env);
        if let Some(info) = FORMAT_INFO_CACHE.get(cache_key) {
            tracing::debug!("Using cached format metadata for {url}");
            return Ok(info);
        }

        let result = retry_with_backoff(RetryConfig::default(), None, || {
            let (code, stdout, stderr) = run_with_timeout(
                &self.binary_path,
                &args,
                &self.env,
                Duration::from_secs(timeouts::SUBPROCESS_METADATA),
            )?;
            if code != 0 {
                return Err(BigTubeError::Network(format!(
                    "yt-dlp returned code {code}: {}",
                    stderr.trim()
                )));
            }
            let raw: Value = serde_json::from_str(&stdout)
                .map_err(|e| BigTubeError::Network(format!("Invalid JSON output: {e}")))?;
            Ok(parse_formats(&raw))
        });

        match result {
            Ok(info) => {
                // Empty formats on YouTube almost always means the bot check
                // stripped them (parse_formats then leaves only the "best"
                // fallback). Surface it so the UI can suggest cookies.
                // Detect by the sole "best" sentinel video — don't also require
                // `audios.is_empty()`, since parse_formats' inject_virtual_options
                // fills the audio column with convert options in exactly this
                // case, which would otherwise mask the bot block behind a broken
                // "Best Available Quality" / "Untitled" dialog.
                let only_fallback = info.videos.len() == 1 && info.videos[0].id == "best";
                if is_yt && only_fallback {
                    tracing::warn!("yt-dlp returned no playable formats for a YouTube URL");
                    Err(DownloadFailure {
                        status: StatusCode::BotBlocked,
                        detail: "YouTube did not provide playable formats.".into(),
                    })
                } else {
                    FORMAT_INFO_CACHE.set(cache_key, info.clone());
                    Ok(info)
                }
            }
            Err(e) => {
                let raw = e.to_string();
                let detail = crate::diagnostics::summarize_error_detail(&raw);
                tracing::error!("Failed to fetch metadata after retries: {detail}");
                let status = if raw.to_ascii_lowercase().contains("private video") {
                    StatusCode::PrivateError
                } else if crate::diagnostics::is_youtube_block_error(&raw) {
                    StatusCode::BotBlocked
                } else if crate::diagnostics::is_format_unavailable_error(&raw) {
                    StatusCode::FormatUnavailable
                } else if crate::diagnostics::is_network_error(&raw) {
                    StatusCode::NetworkError
                } else {
                    StatusCode::UnknownError
                };
                Err(DownloadFailure { status, detail })
            }
        }
    }

    /// Resolve what `selector` will *actually* download, by asking yt-dlp to
    /// simulate the format selection and print the concrete plan. Returns `None`
    /// on any failure (caller should fall back to the original selector — a probe
    /// failure must never block a download). Blocking; call off the UI thread.
    pub fn resolve_plan(&self, url: &str, selector: &str) -> Option<ResolvedPlan> {
        let is_yt = is_youtube_url(url);
        let common = {
            let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
            cfg.get_yt_dlp_common_args()
        };
        let args = build_resolve_args(&common, url, selector, is_yt);
        let (code, stdout, stderr) = run_with_timeout(
            &self.binary_path,
            &args,
            &self.env,
            Duration::from_secs(timeouts::SUBPROCESS_METADATA),
        )
        .ok()?;
        if code != 0 {
            tracing::warn!(
                "resolve_plan: yt-dlp code {code}: {}",
                crate::diagnostics::summarize_error_detail(&stderr)
            );
            return None;
        }
        stdout.lines().find_map(parse_resolve_line)
    }

    /// Start a (blocking) download, reporting progress via `progress`.
    pub fn start_download(&self, params: DownloadParams, progress: &ProgressFn) -> bool {
        *lock(&self.last_params) = Some(params.clone());
        self.state.is_cancelled.store(false, Ordering::SeqCst);
        self.state.is_paused.store(false, Ordering::SeqCst);

        let download_dir = params.download_dir.clone().unwrap_or_else(|| {
            let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
            cfg.get_download_path()
        });
        if !std::path::Path::new(&download_dir).exists() {
            if let Err(e) = std::fs::create_dir_all(&download_dir) {
                tracing::warn!("Could not create download dir {download_dir}: {e}");
            }
        }

        // Disk-space check.
        let estimate = params
            .estimated_size_mb
            .filter(|s| *s > 0.0)
            .unwrap_or(500.0);
        if !check_disk_space(estimate, &download_dir) {
            progress(Progress::status(StatusCode::DiskSpaceError));
            return false;
        }

        progress(Progress::status(StatusCode::Starting));

        let ffmpeg = self
            .env
            .get("PATH")
            .and_then(|path| ffmpeg_in_path(path.as_ref()));
        let has_ffmpeg = ffmpeg.is_some();
        let has_aria2c = which("aria2c").is_some();
        if !has_ffmpeg && requires_ffmpeg(&params) {
            progress(Progress::status(StatusCode::FfmpegError));
            return false;
        }
        {
            let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
            if cfg.get_bool("add_metadata") && !has_ffmpeg {
                progress(Progress::status(StatusCode::FfmpegMissingMetadata));
            }
            // Embedding subtitles needs ffmpeg; warn (we degrade to a sidecar).
            if matches!(cfg.get_string("subtitle_mode").as_str(), "embed" | "both") && !has_ffmpeg {
                progress(Progress::status(StatusCode::FfmpegMissingSubtitles));
            }
        }

        let mut args = {
            let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
            build_download_args(&cfg, &params, &download_dir, has_ffmpeg, has_aria2c)
        };
        if let Some(path) = ffmpeg.as_deref() {
            add_ffmpeg_location(&mut args, path);
        }
        tracing::info!("Command: {} {:?}", self.binary_path, redact_command(&args));

        let _active_output =
            output_path_from_args(&args).map(|path| ActiveOutputGuard::new(path.into()));
        self.run_download(&args, progress)
    }

    fn run_download(&self, args: &[String], progress: &ProgressFn) -> bool {
        let mut cmd = Command::new(&self.binary_path);
        cmd.args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .envs(&self.env);
        new_process_group(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let detail = crate::diagnostics::sanitize_error_detail(&e.to_string());
                tracing::error!("Failed to spawn yt-dlp: {detail}");
                progress(Progress::with_detail(
                    None,
                    StatusCode::UnknownError,
                    Some(detail),
                ));
                return false;
            }
        };
        let pid = child.id();

        // Merge stdout+stderr onto one channel via two reader threads.
        let (tx, rx) = mpsc::channel::<String>();
        for pipe in [
            child.stdout.take().map(Pipe::Out),
            child.stderr.take().map(Pipe::Err),
        ]
        .into_iter()
        .flatten()
        {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let reader: Box<dyn BufRead + Send> = match pipe {
                    Pipe::Out(o) => Box::new(BufReader::new(o)),
                    Pipe::Err(e) => Box::new(BufReader::new(e)),
                };
                for line in reader.lines().map_while(std::result::Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx); // only reader threads hold senders now

        let mut last_log: VecDeque<String> = VecDeque::with_capacity(20);
        let mut current_status = StatusCode::Downloading;
        let mut last_output = Instant::now();
        let mut timed_out = false;
        // Cancel/pause handling: `term_at` is set when we send SIGTERM; `killed`
        // once we've escalated to SIGKILL (so we do it only once).
        let mut term_at: Option<Instant> = None;
        let mut killed = false;

        loop {
            // Honour a cancel/pause by killing the child from HERE, on the worker
            // thread that owns it. Because we haven't reaped it yet, `pid` is
            // guaranteed to still be ours — this removes the PID-reuse race of
            // signalling a stored PID from another thread, and keeps `cancel`/
            // `pause` (which merely set the flag) instant on the caller side.
            if term_at.is_none()
                && (self.state.is_cancelled.load(Ordering::SeqCst)
                    || self.state.is_paused.load(Ordering::SeqCst))
            {
                signal_group(pid, false); // SIGTERM
                term_at = Some(Instant::now());
            } else if !killed && term_at.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                // SIGTERM ignored for 2s → SIGKILL (checked every tick, not only
                // when idle, in case the child keeps emitting output).
                signal_group(pid, true);
                killed = true;
            }
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => {
                    last_output = Instant::now();
                    let line = line.trim().to_string();
                    if last_log.len() == 20 {
                        last_log.pop_front();
                    }
                    // Process before moving the line into the ring buffer, so we
                    // don't clone it on every progress line.
                    self.process_line(&line, &mut current_status, progress);
                    last_log.push_back(line);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if last_output.elapsed() > DOWNLOAD_IDLE_TIMEOUT {
                        timed_out = true;
                        terminate_group(pid, Duration::from_secs(2));
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        let status = child.wait().ok();

        if timed_out {
            progress(Progress::status(StatusCode::Timeout));
            return false;
        }

        let code = status.as_ref().and_then(|s| s.code());
        let signaled_term = terminated_by_sigterm(status.as_ref());
        let cancelled = self.state.is_cancelled.load(Ordering::SeqCst);

        if cancelled {
            // Real user cancel — remove the partial artifacts AND the incomplete
            // output. Checked BEFORE the exit-0 path on purpose: if the cancel
            // lands in the tiny window between spawn and storing the PID, the
            // signal never reaches the child and yt-dlp can still exit 0 — but
            // the user asked to cancel, so honour that instead of reporting it
            // as a completed download.
            if let Some(out) = output_path_from_args(args) {
                cleanup_all_artifacts(&out);
            }
            progress(Progress::status(StatusCode::Cancelled));
            false
        } else if code == Some(0) {
            // Remove any leftover intermediate streams (e.g. the separate webm
            // video/audio) once the merged file exists.
            if let Some(out) = output_path_from_args(args) {
                cleanup_intermediates(&out);
            }
            progress(Progress::new(Some("100%".into()), StatusCode::Completed));
            true
        } else if signaled_term {
            // A PAUSE also SIGTERMs the child, but must keep its files for
            // resume — so, unlike a cancel, don't clean anything here.
            progress(Progress::status(StatusCode::Cancelled));
            false
        } else {
            let err = analyze_error(&last_log);
            let detail = crate::diagnostics::summarize_error_detail(
                &last_log.iter().cloned().collect::<Vec<_>>().join("\n"),
            );
            let detail = if detail.is_empty() {
                format!("yt-dlp exited with status {code:?} without diagnostic output")
            } else {
                detail
            };
            tracing::error!("Download failed (code {code:?}): {detail}");
            progress(Progress::with_detail(None, err, Some(detail)));
            false
        }
    }

    fn process_line(&self, line: &str, current_status: &mut StatusCode, progress: &ProgressFn) {
        if line.contains("[Merger]") {
            *current_status = StatusCode::Merging;
            progress(Progress::status(*current_status));
        } else if line.contains("[ExtractAudio]") {
            *current_status = StatusCode::Extracting;
            progress(Progress::status(*current_status));
        }

        // Structured download progress (our template): percent + size/speed/ETA.
        if line.starts_with(DL_MARK) {
            if let Some((percent, detail)) = parse_dl_progress(line) {
                *current_status = StatusCode::Downloading;
                progress(Progress::with_detail(
                    percent,
                    StatusCode::Downloading,
                    detail,
                ));
            }
            return;
        }

        // aria2c external-downloader progress: yt-dlp's template is silent while
        // aria2c owns the transfer, so parse aria2c's own `--summary-interval`
        // line instead (the row would otherwise sit at "Starting…" until done).
        if let Some((percent, detail)) = parse_aria2c_progress(line) {
            *current_status = StatusCode::Downloading;
            progress(Progress::with_detail(
                percent,
                StatusCode::Downloading,
                detail,
            ));
            return;
        }

        // Post-process phase progress (merge/extract): percent only.
        if line.contains('%') && line.contains("[postprocess]") {
            if let Some(c) = PROGRESS_REGEX.captures(line) {
                let percent = format!("{}%", &c[1]);
                let display = if *current_status != StatusCode::Downloading {
                    *current_status
                } else {
                    StatusCode::Processing
                };
                progress(Progress::new(Some(percent), display));
            }
        }
    }

    /// Request cancellation. Only sets a flag (instant, safe from any thread);
    /// the download worker sees it, kills the child it owns, and emits the
    /// terminal Cancelled event. Cleaning the artifacts is keyed off this flag.
    pub fn cancel(&self) {
        self.state.is_cancelled.store(true, Ordering::SeqCst);
    }

    /// Request a pause. Like [`cancel`](Self::cancel) it only sets a flag; the
    /// worker SIGTERMs the child but the files are kept for a later `resume`.
    pub fn pause(&self) {
        self.state.is_paused.store(true, Ordering::SeqCst);
    }

    /// Resume a paused download using stored params (`resume`). Blocking.
    pub fn resume(&self, progress: &ProgressFn) -> bool {
        let params = {
            let guard = lock(&self.last_params);
            guard.clone()
        };
        let Some(mut params) = params else {
            tracing::error!("Cannot resume: no previous download stored.");
            return false;
        };
        params.force_overwrite = false;
        progress(Progress::status(StatusCode::Resuming));
        self.start_download(params, progress)
    }
}

enum Pipe {
    Out(std::process::ChildStdout),
    Err(std::process::ChildStderr),
}

#[cfg(unix)]
fn terminated_by_sigterm(status: Option<&std::process::ExitStatus>) -> bool {
    use std::os::unix::process::ExitStatusExt;
    status.and_then(|s| s.signal()) == Some(15)
}

#[cfg(not(unix))]
fn terminated_by_sigterm(_status: Option<&std::process::ExitStatus>) -> bool {
    false
}

fn check_disk_space(estimated_size_mb: f64, path: &str) -> bool {
    match fs_free_mb(path) {
        Some(free_mb) => {
            let required = estimated_size_mb * 1.1 + MIN_FREE_SPACE_MB;
            if free_mb < required {
                tracing::warn!(
                    "Insufficient disk space: {free_mb:.1}MB free, need {required:.1}MB"
                );
                false
            } else {
                true
            }
        }
        None => true, // continue if we can't check
    }
}

#[cfg(unix)]
fn fs_free_mb(path: &str) -> Option<f64> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    let c = CString::new(path).ok()?;
    unsafe {
        let mut stat = MaybeUninit::<libc::statvfs>::uninit();
        if libc::statvfs(c.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        let stat = stat.assume_init();
        let free = stat.f_bavail as f64 * stat.f_frsize as f64;
        Some(free / 1024.0 / 1024.0)
    }
}

#[cfg(not(unix))]
fn fs_free_mb(_path: &str) -> Option<f64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn ffmpeg_is_resolved_from_child_path_and_must_be_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("ffmpeg");
        std::fs::write(&binary, b"test").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(ffmpeg_in_path(dir.path().as_os_str()).is_none());
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(ffmpeg_in_path(dir.path().as_os_str()), Some(binary.clone()));
        let mut args = vec!["-f".into(), "best".into(), "https://example.test".into()];
        add_ffmpeg_location(&mut args, &binary);
        assert_eq!(args[2], "--ffmpeg-location");
        assert_eq!(args[3], binary.to_string_lossy());
        assert_eq!(args[4], "https://example.test");
    }

    #[test]
    fn merge_and_audio_conversion_require_ffmpeg() {
        let mut params = DownloadParams {
            url: "https://example.test".into(),
            format_id: "137+140/best".into(),
            title: "test".into(),
            ext: "mp4".into(),
            force_overwrite: false,
            estimated_size_mb: None,
            download_dir: None,
            subfolder: None,
            subtitles: None,
        };
        assert!(requires_ffmpeg(&params));
        params.format_id = "18".into();
        assert!(!requires_ffmpeg(&params));
        params.format_id = "bestaudio/best".into();
        params.ext = "mp3".into();
        assert!(requires_ffmpeg(&params));
    }

    fn cfg() -> (tempfile::TempDir, ConfigManager) {
        let dir = tempfile::tempdir().unwrap();
        let mut c = ConfigManager::new(dir.path().join("config"), dir.path().join("data"));
        c.ensure_dirs();
        (dir, c)
    }

    fn empty_parsed_info(title: &str) -> ParsedInfo {
        ParsedInfo {
            id: None,
            title: title.into(),
            url: String::new(),
            thumbnail: None,
            uploader: String::new(),
            duration: 0.0,
            videos: Vec::new(),
            audios: Vec::new(),
            subs: Vec::new(),
            has_auto_subs: false,
        }
    }

    #[test]
    fn format_info_cache_reuses_entries_and_evicts_oldest() {
        let cache = FormatInfoCache::new();
        cache.set(1, empty_parsed_info("first"));
        assert_eq!(cache.get(1).unwrap().title, "first");

        for key in 2..=(FORMAT_INFO_CACHE_CAPACITY as u64 + 1) {
            cache.set(key, empty_parsed_info("cached"));
        }

        assert!(cache.get(1).is_none());
        assert!(cache.get(FORMAT_INFO_CACHE_CAPACITY as u64 + 1).is_some());
    }

    #[test]
    fn format_info_cache_key_changes_with_url_or_downloader_options() {
        let env = HashMap::new();
        let args = vec!["--cookies".into(), "/tmp/cookies.txt".into()];
        assert_ne!(
            format_info_cache_key("https://example.test/a", &args, &env),
            format_info_cache_key("https://example.test/b", &args, &env)
        );
        let changed_args = vec!["--cookies".into(), "/tmp/other-cookies.txt".into()];
        assert_ne!(
            format_info_cache_key("https://example.test/a", &args, &env),
            format_info_cache_key("https://example.test/a", &changed_args, &env)
        );
    }

    #[test]
    fn subtitle_args_modes() {
        assert!(subtitle_args("off", "en", true, true).is_empty());

        let embed = subtitle_args("embed", "pt, en", false, true);
        assert!(embed.contains(&"--embed-subs".to_string()));
        assert!(!embed.contains(&"--write-sub".to_string()));
        let i = embed.iter().position(|a| a == "--sub-langs").unwrap();
        assert_eq!(embed[i + 1], "pt,en");

        let file = subtitle_args("file", "en", false, true);
        assert!(file.contains(&"--write-sub".to_string()));
        assert!(!file.contains(&"--embed-subs".to_string()));

        let both = subtitle_args("both", "en", true, true);
        assert!(both.contains(&"--write-sub".to_string()));
        assert!(both.contains(&"--embed-subs".to_string()));
        assert!(both.contains(&"--write-auto-sub".to_string()));

        // No ffmpeg: an embed request degrades to writing a sidecar file.
        let no_ff = subtitle_args("embed", "en", false, false);
        assert!(no_ff.contains(&"--write-sub".to_string()));
        assert!(!no_ff.contains(&"--embed-subs".to_string()));
    }

    #[test]
    fn sponsorblock_args_modes() {
        // Off (or unknown) and missing ffmpeg both yield nothing.
        assert!(sponsorblock_args("off", "sponsor", true).is_empty());
        assert!(sponsorblock_args("remove", "sponsor", false).is_empty());

        let mark = sponsorblock_args("mark", "sponsor,selfpromo", true);
        assert_eq!(mark[0], "--sponsorblock-mark");
        assert_eq!(mark[1], "sponsor,selfpromo");

        let remove = sponsorblock_args("remove", "sponsor", true);
        assert_eq!(remove[0], "--sponsorblock-remove");

        // Junk categories are dropped and fall back to the default set.
        let cleaned = sponsorblock_args("mark", "bogus, sponsor , evil", true);
        assert_eq!(cleaned[1], "sponsor");
        let empty = sponsorblock_args("mark", "nope", true);
        assert_eq!(empty[1], "sponsor,selfpromo,interaction");
    }

    #[test]
    fn redacts_sensitive_args() {
        let cmd = vec![
            "--user-agent".to_string(),
            "secret-ua".to_string(),
            "--newline".to_string(),
        ];
        let r = redact_command(&cmd);
        assert_eq!(r, vec!["--user-agent", "<redacted>", "--newline"]);
    }

    #[test]
    fn metadata_args_youtube() {
        let args = build_metadata_args(&[], "https://youtu.be/x", true);
        assert!(args.contains(&"--dump-single-json".to_string()));
        // We rely on yt-dlp's default client (bot-resistant): no forced player_client.
        assert!(!args.iter().any(|a| a.contains("player_client")));
        assert!(args.iter().any(|a| a.contains("player_skip=configs")));
        assert_eq!(args.last().unwrap(), "https://youtu.be/x");
    }

    #[test]
    fn download_args_video_merges_bestaudio() {
        let (_d, c) = cfg();
        let params = DownloadParams {
            url: "https://youtu.be/x".into(),
            format_id: "137".into(),
            title: "My Video".into(),
            ext: "mp4".into(),
            force_overwrite: false,
            estimated_size_mb: None,
            download_dir: None,
            subfolder: None,
            subtitles: None,
        };
        let args = build_download_args(&c, &params, "/tmp/dl", false, false);
        // single video id -> "+bestaudio/best"
        let f_idx = args.iter().position(|a| a == "-f").unwrap();
        assert_eq!(args[f_idx + 1], "137+bestaudio/best");
        assert!(args.contains(&"--merge-output-format".to_string()));
        assert!(args.contains(&"--continue".to_string()));
        assert!(args.contains(&"--abort-on-unavailable-fragments".to_string()));
        assert!(args.contains(&"--fragment-retries".to_string()));
        assert!(!args.contains(&"--ignore-errors".to_string()));
        assert!(args.iter().any(|a| a == "/tmp/dl/My Video.mp4"));
        // No forced player_client: download uses the same default client as
        // metadata listing, so picked ids resolve and bot-block is minimized.
        assert!(!args.iter().any(|a| a.contains("player_client")));
    }

    #[test]
    fn download_args_aria2c_only_when_present_and_enabled() {
        let (_d, mut c) = cfg();
        let params = DownloadParams {
            url: "https://youtu.be/x".into(),
            format_id: "137".into(),
            title: "My Video".into(),
            ext: "mp4".into(),
            force_overwrite: false,
            estimated_size_mb: None,
            download_dir: None,
            subfolder: None,
            subtitles: None,
        };
        // Enabled explicitly + aria2c present → wire it up as the downloader.
        c.set_mem("use_aria2c", serde_json::json!(true));
        let args = build_download_args(&c, &params, "/tmp/dl", false, true);
        let d = args.iter().position(|a| a == "--downloader").unwrap();
        assert_eq!(args[d + 1], "aria2c");
        assert!(args.iter().any(|a| a == "--downloader-args"));
        // Enabled but aria2c missing → never reference it (yt-dlp would error).
        let args = build_download_args(&c, &params, "/tmp/dl", false, false);
        assert!(!args.iter().any(|a| a == "aria2c"));
        // Present but disabled by the user → left off.
        c.set_mem("use_aria2c", serde_json::json!(false));
        let args = build_download_args(&c, &params, "/tmp/dl", false, true);
        assert!(!args.iter().any(|a| a == "aria2c"));
    }

    #[test]
    fn download_args_subfolder_groups_output() {
        let (_d, c) = cfg();
        let params = DownloadParams {
            url: "https://youtu.be/x".into(),
            format_id: "137".into(),
            title: "My Video".into(),
            ext: "mp4".into(),
            force_overwrite: false,
            estimated_size_mb: None,
            download_dir: None,
            subfolder: Some("Some Artist".into()),
            subtitles: None,
        };
        let args = build_download_args(&c, &params, "/tmp/dl", false, false);
        // Output lands under the artist subfolder.
        assert!(args.iter().any(|a| a == "/tmp/dl/Some Artist/My Video.mp4"));
    }

    #[test]
    fn download_args_audio_extraction() {
        let (_d, c) = cfg();
        let params = DownloadParams {
            url: "https://youtu.be/x".into(),
            format_id: "bestaudio[acodec^=opus]/bestaudio/best".into(),
            title: "Song".into(),
            ext: "mp3".into(),
            force_overwrite: false,
            estimated_size_mb: None,
            download_dir: None,
            subfolder: None,
            subtitles: None,
        };
        let args = build_download_args(&c, &params, "/tmp/dl", true, false);
        let format_arg = args.iter().position(|a| a == "-f").unwrap();
        assert_eq!(
            args[format_arg + 1],
            "bestaudio[acodec^=opus]/bestaudio/best"
        );
        assert!(args.contains(&"--extract-audio".to_string()));
        let af = args.iter().position(|a| a == "--audio-format").unwrap();
        assert_eq!(args[af + 1], "mp3");
        let aq = args.iter().position(|a| a == "--audio-quality").unwrap();
        assert_eq!(args[aq + 1], "0");
        // Cover art is embedded (and normalized to jpg so nothing is left over).
        assert!(args.contains(&"--embed-thumbnail".to_string()));
        let ct = args
            .iter()
            .position(|a| a == "--convert-thumbnails")
            .unwrap();
        assert_eq!(args[ct + 1], "jpg");
    }

    #[test]
    fn download_args_audio_cover_skipped_for_wav_and_without_ffmpeg() {
        let (_d, c) = cfg();
        let params = DownloadParams {
            url: "https://youtu.be/x".into(),
            format_id: "bestaudio/best".into(),
            title: "Song".into(),
            ext: "wav".into(),
            force_overwrite: false,
            estimated_size_mb: None,
            download_dir: None,
            subfolder: None,
            subtitles: None,
        };
        // WAV cannot carry cover art → never embed.
        let args = build_download_args(&c, &params, "/tmp/dl", true, false);
        assert!(!args.contains(&"--embed-thumbnail".to_string()));

        // No ffmpeg → can't convert/embed thumbnails, so skip for mp3 too.
        let mp3 = DownloadParams {
            ext: "mp3".into(),
            ..params
        };
        let args = build_download_args(&c, &mp3, "/tmp/dl", false, false);
        assert!(!args.contains(&"--embed-thumbnail".to_string()));
    }

    #[test]
    fn parse_formats_classifies_and_injects() {
        let info = json!({
            "id": "abc", "title": "T", "duration": 100,
            "webpage_url": "http://x",
            "formats": [
                {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128, "filesize": 1048576},
                {"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "fps": 30, "filesize": 10485760}
            ]
        });
        let parsed = parse_formats(&info);
        // AV1 + Opus are required for the MKV shortcut.
        assert!(!parsed.videos.iter().any(|v| v.codec == "mkv_merge"));
        assert!(parsed.videos.iter().any(|v| v.resolution == 1080));
        // Audio list starts with MP3 conversion, using the best Opus source.
        assert_eq!(parsed.audios[0].ext, "mp3");
        assert_eq!(
            parsed.audios[0].id,
            "bestaudio[acodec^=opus]/bestaudio/best"
        );
    }

    #[test]
    fn mkv_option_selects_av1_and_opus_only() {
        let info = json!({
            "id": "abc", "title": "T", "duration": 100,
            "webpage_url": "http://x",
            "formats": [
                {"format_id": "251", "ext": "webm", "vcodec": "none", "acodec": "opus", "abr": 128, "filesize": 1048576},
                {"format_id": "399", "ext": "mp4", "vcodec": "av01.0.09M.08", "acodec": "none", "height": 1080, "fps": 30, "filesize": 5242880},
                {"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "fps": 30, "filesize": 10485760}
            ]
        });
        let parsed = parse_formats(&info);
        let mkv = parsed.videos.first().expect("MKV shortcut");

        assert_eq!(mkv.codec, "mkv_merge");
        assert_eq!(mkv.ext, "mkv");
        assert_eq!(mkv.id, "bestvideo[vcodec^=av01]+bestaudio[acodec^=opus]");
        assert_eq!(mkv.resolution, 1080);
        assert!((mkv.size_val - 6.0).abs() < 0.05);
    }

    #[test]
    fn parse_resolve_line_extracts_real_plan() {
        // The exact shape yt-dlp emits for a merged 1080p60 H.264 + AAC pick.
        let plan = parse_resolve_line("299+258|||avc1.64002a|||mp4a.40.2|||1080|||60|||288387264")
            .expect("valid line");
        assert_eq!(plan.format_id, "299+258");
        assert_eq!(plan.vcodec, "avc1.64002a");
        assert_eq!(plan.acodec, "mp4a.40.2");
        assert_eq!(plan.height, 1080);
        assert_eq!(plan.fps, 60);
        assert!((plan.size_mb - 275.0).abs() < 1.0); // 288387264 B ≈ 275 MiB
    }

    #[test]
    fn parse_resolve_line_handles_na_and_malformed() {
        // Missing size/fps come through as zero, not a parse panic.
        let plan = parse_resolve_line("137|||avc1.640028|||NA|||1080|||NA|||NA").unwrap();
        assert_eq!(plan.format_id, "137");
        assert_eq!(plan.acodec, "");
        assert_eq!(plan.fps, 0);
        assert_eq!(plan.size_mb, 0.0);
        // No concrete id / too few fields -> None.
        assert!(parse_resolve_line("NA|||x|||y|||z|||0|||0").is_none());
        assert!(parse_resolve_line("just-some-text").is_none());
    }

    #[test]
    fn muxed_only_video_still_offers_audio_extraction() {
        // A source with only a combined (muxed) format — no audio-only stream.
        let info = json!({
            "duration": 100.0,
            "formats": [
                {"format_id": "18", "ext": "mp4", "vcodec": "avc1.42001E", "acodec": "mp4a.40.2", "height": 360, "filesize": 5_000_000}
            ]
        });
        let parsed = parse_formats(&info);
        assert_eq!(parsed.videos[0].acodec, "mp4a.40.2");
        // Audio tab starts with MP3 conversion from the best Opus source.
        assert!(!parsed.audios.is_empty());
        assert_eq!(
            parsed.audios[0].id,
            "bestaudio[acodec^=opus]/bestaudio/best"
        );
        assert_eq!(parsed.audios[0].ext, "mp3");
    }

    #[test]
    fn mp3_option_prefers_opus_source_before_transcoding() {
        let options = audio_convert_options();
        let mp3 = options.first().expect("MP3 conversion option");

        assert_eq!(mp3.ext, "mp3");
        assert_eq!(mp3.codec, "mp3_convert");
        assert_eq!(mp3.id, "bestaudio[acodec^=opus]/bestaudio/best");
        assert_eq!(options[1].ext, "m4a");
        assert_eq!(options[1].id, "bestaudio/best");
    }

    #[test]
    fn build_resolve_args_simulates_and_prints() {
        let args = build_resolve_args(&[], "https://youtu.be/x", "137+bestaudio/best", true);
        assert!(args.iter().any(|a| a == "--simulate"));
        assert!(args.iter().any(|a| a == "--print"));
        // Selector is passed verbatim after -f.
        let i = args.iter().position(|a| a == "-f").unwrap();
        assert_eq!(args[i + 1], "137+bestaudio/best");
        // YouTube gets the player_skip arg; the url is last.
        assert!(args.iter().any(|a| a == "youtube:player_skip=configs"));
        assert_eq!(args.last().unwrap(), "https://youtu.be/x");
    }

    #[test]
    fn video_selector_is_height_aware() {
        // Plain id -> exact id first, then best at/below the chosen height
        // (never a silent drop to ~360p), then any best. Unknown codec adds no
        // codec constraint.
        let sel = video_selector("137", 1080, "");
        assert_eq!(
            sel,
            "137+bestaudio/bestvideo[height<=1080]+bestaudio/best[height<=1080]/best"
        );
        // Unknown height -> simple fallback.
        assert_eq!(video_selector("18", 0, ""), "18+bestaudio/best");
        // Composite/virtual ids are passed through untouched.
        assert_eq!(
            video_selector("bestvideo+bestaudio/best", 1080, "avc1.640028"),
            "bestvideo+bestaudio/best"
        );
        assert_eq!(video_selector("", 720, ""), "");
    }

    #[test]
    fn video_selector_keeps_codec_on_fallback() {
        // H.264 pick: the codec-constrained fallbacks (vcodec^=avc) must come
        // BEFORE the generic ones, so an unavailable exact id stays H.264
        // instead of silently becoming AV1.
        let sel = video_selector("137", 1080, "avc1.640028");
        assert_eq!(
            sel,
            "137+bestaudio\
             /bestvideo[height<=1080][vcodec^=avc]+bestaudio\
             /best[height<=1080][vcodec^=avc]\
             /bestvideo[height<=1080]+bestaudio/best[height<=1080]/best"
        );
        // AV1 pick stays AV1; VP9 pick stays VP9.
        assert!(video_selector("399", 1080, "av01.0.09M.08").contains("[vcodec^=av01]"));
        assert!(video_selector("248", 1080, "vp9").contains("[vcodec^=vp]"));
    }

    #[test]
    fn video_selector_with_audio_keeps_selected_audio_codec_on_fallback() {
        let sel = video_selector_with_audio("137", 1080, "avc1.640028", "140", "mp4a");
        assert!(sel.starts_with("137+140/"));
        assert!(sel.contains("[vcodec^=avc]+bestaudio[acodec^=mp4a]"));
        assert!(sel.contains("/best[height<=1080][vcodec^=avc][acodec^=mp4a]"));
        assert!(sel.ends_with("/best[height<=1080][acodec^=mp4a]"));

        let opus = video_selector_with_audio("137", 1080, "avc1", "251", "opus");
        assert!(opus.contains("[acodec^=opus]"));
        assert!(!opus.ends_with("/best"));
    }

    #[test]
    fn video_selector_with_audio_does_not_rewrite_composite_selectors() {
        assert_eq!(
            video_selector_with_audio("bestvideo+bestaudio/best", 1080, "avc1", "140", "mp4a"),
            "bestvideo+bestaudio/best"
        );
    }

    #[test]
    fn video_only_size_includes_audio() {
        // 1080p video-only (10 MB) + best audio (1 MB) should report ~11 MB,
        // not the bare 10 MB video size — so it matches the merged file.
        let info = json!({
            "id": "abc", "title": "T", "duration": 100, "webpage_url": "http://x",
            "formats": [
                {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128, "filesize": 1048576},
                {"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "fps": 30, "filesize": 10485760}
            ]
        });
        let parsed = parse_formats(&info);
        let v1080 = parsed
            .videos
            .iter()
            .find(|v| v.resolution == 1080 && v.id == "137")
            .expect("1080p row");
        // 10 MiB video + 1 MiB audio = 11 MiB.
        assert!(
            (v1080.size_val - 11.0).abs() < 0.05,
            "expected ~11 MB, got {}",
            v1080.size_val
        );
        assert_eq!(v1080.video_size_val, Some(10.0));
        assert!(v1080.size_exact);
    }

    #[test]
    fn approximate_sizes_are_marked_with_tilde() {
        // A format with only filesize_approx (no exact filesize) is an estimate:
        // its label must carry "~" so the dialog doesn't promise a precise size.
        let info = json!({
            "id": "abc", "title": "T", "duration": 235, "webpage_url": "http://x",
            "formats": [
                {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128, "filesize_approx": 3000000},
                {"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "fps": 30, "filesize_approx": 80000000}
            ]
        });
        let parsed = parse_formats(&info);
        let video = parsed
            .videos
            .iter()
            .find(|v| v.resolution == 1080 && v.id == "137")
            .expect("1080p row");
        assert!(!video.size_exact);
        assert_eq!(video.video_size_val, Some(80_000_000.0 / 1024.0 / 1024.0));
        assert!(video.size.starts_with('~'));
        let v = parsed.videos.iter().find(|v| v.id == "137").unwrap();
        assert!(
            v.size.starts_with('~'),
            "estimate must show ~, got {}",
            v.size
        );
        let a = parsed.audios.iter().find(|a| a.id == "140").unwrap();
        assert!(
            a.size.starts_with('~'),
            "estimate must show ~, got {}",
            a.size
        );

        // Exact filesize on both parts -> NO tilde.
        let exact = json!({
            "id": "abc", "title": "T", "duration": 100, "webpage_url": "http://x",
            "formats": [
                {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128, "filesize": 1048576},
                {"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "fps": 30, "filesize": 10485760}
            ]
        });
        let parsed = parse_formats(&exact);
        let v = parsed.videos.iter().find(|v| v.id == "137").unwrap();
        assert!(
            !v.size.starts_with('~'),
            "exact must NOT show ~, got {}",
            v.size
        );
    }

    #[test]
    fn bitrate_only_size_is_unknown_instead_of_a_misleading_estimate() {
        let (size_mb, exact) = extract_size_mb(&json!({"tbr": 5000.0}), 3600.0);
        assert_eq!(size_mb, 0.0);
        assert!(!exact);
        assert_eq!(size_label(size_mb, exact), "? MB");
    }

    #[test]
    fn collapse_keeps_one_per_resolution_and_codec_prefers_h264_first() {
        // 1080p in 3 codecs (+ a duplicate H.264 bitrate) and 720p in H.264:
        // each (resolution, codec family) yields one row, so 1080p exposes its
        // H.264 / VP9 / AV1 variants. The H.264 row is kept for its family and
        // sorts first within the resolution (most compatible).
        let info = json!({
            "id": "abc", "title": "T", "duration": 100, "webpage_url": "http://x",
            "formats": [
                {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128, "filesize": 1048576},
                {"format_id": "399", "ext": "mp4", "vcodec": "av01.0.09M.08", "acodec": "none", "height": 1080, "fps": 30, "filesize": 5242880},
                {"format_id": "248", "ext": "webm", "vcodec": "vp9", "acodec": "none", "height": 1080, "fps": 30, "filesize": 7340032},
                {"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "fps": 30, "filesize": 10485760},
                {"format_id": "137b", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "fps": 30, "filesize": 9000000},
                {"format_id": "136", "ext": "mp4", "vcodec": "avc1.4d401f", "acodec": "none", "height": 720, "fps": 30, "filesize": 5242880}
            ]
        });
        let parsed = parse_formats(&info);
        let real: Vec<_> = parsed
            .videos
            .iter()
            .filter(|v| v.codec != "mkv_merge")
            .collect();
        // 1080p×3 codecs (the duplicate H.264 bitrate collapses) + 720p×1 = 4.
        assert_eq!(real.len(), 4, "one row per (resolution, codec family)");
        let r1080: Vec<_> = real.iter().filter(|v| v.resolution == 1080).collect();
        assert_eq!(r1080.len(), 3, "1080p exposes H.264/VP9/AV1");
        // The biggest-bitrate H.264 (137, 10 MiB) wins its family over 137b.
        let h264 = r1080.iter().find(|v| v.codec.contains("avc")).unwrap();
        assert_eq!(h264.id, "137");
        // H.264 sorts first among the 1080p rows (most compatible codec).
        assert!(real[0].codec.contains("avc") && real[0].resolution == 1080);
    }

    #[test]
    fn cleanup_removes_only_yt_dlp_intermediates() {
        let dir = std::env::temp_dir().join(format!("bt_cleanup_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mk = |n: &str| {
            let p = dir.join(n);
            std::fs::write(&p, b"x").unwrap();
            p
        };
        let out = mk("My Video.mp4");
        let frag_v = mk("My Video.f313.webm");
        let frag_a = mk("My Video.f251.webm");
        let part = mk("My Video.mp4.part");
        let aria2 = mk("My Video.f401.mp4.part.aria2"); // aria2c control file
        let unrelated = mk("Other Movie.mkv"); // different stem -> keep
        let user_webm = mk("My Video extras.webm"); // shares prefix but not a frag -> keep

        cleanup_intermediates(out.to_str().unwrap());

        assert!(out.exists(), "merged output kept");
        assert!(!frag_v.exists(), "webm video fragment removed");
        assert!(!frag_a.exists(), "webm audio fragment removed");
        assert!(!part.exists(), ".part removed");
        assert!(!aria2.exists(), ".aria2 control file removed");
        assert!(unrelated.exists(), "unrelated file kept");
        assert!(user_webm.exists(), "non-fragment sibling kept");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_all_artifacts_removes_output_and_intermediates() {
        let dir = std::env::temp_dir().join(format!("bt_cancel_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mk = |n: &str| {
            let p = dir.join(n);
            std::fs::write(&p, b"x").unwrap();
            p
        };
        let out = mk("My Video.mp4");
        let frag = mk("My Video.f137.mp4");
        let part = mk("My Video.mp4.part");
        let unrelated = mk("Other.mkv");

        cleanup_all_artifacts(out.to_str().unwrap());

        // On cancel, even the (incomplete) merged output is removed.
        assert!(!out.exists(), "cancelled output removed");
        assert!(!frag.exists(), "fragment removed");
        assert!(!part.exists(), ".part removed");
        assert!(unrelated.exists(), "unrelated file kept");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_preserves_fragments_for_another_active_format() {
        let dir = std::env::temp_dir().join(format!("bt_cleanup_active_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mk = |n: &str| {
            let p = dir.join(n);
            std::fs::write(&p, b"x").unwrap();
            p
        };
        let selected = mk("Same title.mp3");
        let other_format = dir.join("Same title.mkv");
        let other_fragment = mk("Same title.f399.mp4");
        let active = ActiveOutputGuard::new(other_format);

        cleanup_all_artifacts(selected.to_str().unwrap());

        assert!(!selected.exists(), "selected output removed");
        assert!(
            other_fragment.exists(),
            "another active format's fragment is preserved"
        );

        drop(active);
        cleanup_intermediates(selected.to_str().unwrap());
        assert!(
            !other_fragment.exists(),
            "stale fragment can be cleaned after sibling download ends"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn analyze_error_detects_bot_block_before_drm() {
        let mut log = VecDeque::new();
        log.push_back("ERROR: [youtube] xyz: Sign in to confirm you're not a bot.".to_string());
        // Must be BotBlocked, NOT DrmError (the message also contains "sign").
        assert_eq!(analyze_error(&log), StatusCode::BotBlocked);
    }

    #[test]
    fn parse_dl_progress_builds_detail() {
        // 12 MiB downloaded of 48 MiB total (raw byte counts).
        let line = "@BTDL@ 25.0%|||12582912|||50331648|||NA|||2.10MiB/s|||00:15";
        let (percent, detail) = parse_dl_progress(line).unwrap();
        assert_eq!(percent.as_deref(), Some("25.0%"));
        assert_eq!(
            detail.as_deref(),
            Some("12.0 MiB / 48.0 MiB · 2.10MiB/s · ETA 00:15")
        );
    }

    #[test]
    fn parse_dl_progress_hides_estimate_total_and_skips_na() {
        // Only an estimate total (exact is NA) -> total is hidden, leaving the
        // honest "downloaded · ETA" (speed NA -> omitted). This avoids the
        // jittery "X / Y" that the recomputed estimate would produce.
        let line = "@BTDL@ 10.0%|||1048576|||NA|||52428800|||NA|||01:00";
        let (_p, detail) = parse_dl_progress(line).unwrap();
        assert_eq!(detail.as_deref(), Some("1.0 MiB · ETA 01:00"));
        // Non-progress line -> None.
        assert!(parse_dl_progress("[download] 50%").is_none());
    }

    #[test]
    fn parse_aria2c_progress_with_and_without_eta() {
        // Real aria2c `--summary-interval` line with ETA (longer transfer).
        let (percent, detail) =
            parse_aria2c_progress("[#a8fc9e 12MiB/45MiB(26%) CN:16 DL:5.2MiB ETA:6s]").unwrap();
        assert_eq!(percent.as_deref(), Some("26%"));
        assert_eq!(detail.as_deref(), Some("12MiB / 45MiB · 5.2MiB/s · ETA 6s"));
        // Short/fast transfer: no ETA field.
        let (percent, detail) =
            parse_aria2c_progress("[#289f08 416KiB/614KiB(67%) CN:1 DL:1.3MiB]").unwrap();
        assert_eq!(percent.as_deref(), Some("67%"));
        assert_eq!(detail.as_deref(), Some("416KiB / 614KiB · 1.3MiB/s"));
        // Non-aria2c lines -> None.
        assert!(parse_aria2c_progress("[download] 50% of 10MiB").is_none());
        assert!(parse_aria2c_progress("@BTDL@ 25.0%|||1|||2|||NA|||NA|||NA").is_none());
    }

    #[test]
    fn analyze_error_maps_keywords() {
        let mut log = VecDeque::new();
        log.push_back("ERROR: ffmpeg not found".to_string());
        assert_eq!(analyze_error(&log), StatusCode::FfmpegError);
        let mut log2 = VecDeque::new();
        log2.push_back("This is a private video".to_string());
        assert_eq!(analyze_error(&log2), StatusCode::PrivateError);
    }

    #[test]
    fn analyze_error_identifies_unavailable_format() {
        let mut log = VecDeque::new();
        log.push_back("WARNING: Only images are available for download.".to_string());
        log.push_back("ERROR: Requested format is not available.".to_string());
        assert_eq!(analyze_error(&log), StatusCode::FormatUnavailable);
    }
}

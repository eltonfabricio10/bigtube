//! Resolve a playable stream URL via yt-dlp, mirroring
//! `PlayerController._extract_stream_url`. Local files pass through unchanged.
//!
//! YouTube preview extraction tries an ordered chain of player-client
//! strategies (see [`PreviewStrategy`]): the default clients currently hand
//! out video URLs the CDN refuses with HTTP 403 (PO-token enforcement),
//! while the `android_vr` client's muxed format is still served. A strategy
//! that fails to extract falls through to the next one, and the GUI can ask
//! for the next strategy again if GStreamer still gets a 403.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::config;
use crate::helpers::is_youtube_url;
use crate::process::run_with_timeout;
use crate::validators::timeouts;

const PREVIEW_FORMAT_SELECTOR: &str =
    "18/best[height<=360][vcodec!=none][acodec!=none][protocol^=http]/best[vcodec!=none][acodec!=none]/best";
const HEADERS_MARKER: &str = "__BIGTUBE_HTTP_HEADERS__";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamUrls {
    pub video: StreamSource,
    pub audio: Option<StreamSource>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamSource {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamError {
    AccessBlocked,
    FormatUnavailable(String),
    ExtractionFailed(String),
}

/// One way of asking yt-dlp for a preview stream. YouTube URLs try
/// `AndroidVr` first — measured 2026-12-17, its muxed 360p stream is served
/// (HTTP 206 at the head and mid-file) while the default clients' video
/// URLs are refused with 403 from the first byte. `Default` keeps the
/// previous behaviour as the fallback for videos `android_vr` cannot serve
/// (e.g. made-for-kids, or ones needing account cookies). Other sites only
/// ever use `Default`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewStrategy {
    AndroidVr,
    Default,
}

const YOUTUBE_STRATEGIES: &[PreviewStrategy] =
    &[PreviewStrategy::AndroidVr, PreviewStrategy::Default];
const DEFAULT_STRATEGIES: &[PreviewStrategy] = &[PreviewStrategy::Default];

/// The ordered preview strategies for `url`, most preferred first.
pub fn preview_strategies(url: &str) -> &'static [PreviewStrategy] {
    if is_youtube_url(url) {
        YOUTUBE_STRATEGIES
    } else {
        DEFAULT_STRATEGIES
    }
}

impl PreviewStrategy {
    /// The strategy to try after this one for `url`, if any remains.
    pub fn next(self, url: &str) -> Option<PreviewStrategy> {
        let strategies = preview_strategies(url);
        let position = strategies.iter().position(|s| *s == self)?;
        strategies.get(position + 1).copied()
    }
}

fn build_preview_args(common_args: &[String], url: &str, strategy: PreviewStrategy) -> Vec<String> {
    let mut args = vec![
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "-f".to_string(),
        PREVIEW_FORMAT_SELECTOR.to_string(),
        "--print".to_string(),
        format!("{HEADERS_MARKER}%(http_headers)j"),
        "-g".to_string(),
    ];
    if strategy == PreviewStrategy::AndroidVr {
        args.push("--extractor-args".to_string());
        args.push("youtube:player_client=android_vr".to_string());
    }
    args.extend_from_slice(common_args);
    args.push(url.to_string());
    args
}

fn parse_preview_output(output: &str) -> Result<StreamUrls, StreamError> {
    let mut stream_url = None;
    let mut headers = Vec::new();
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some(json) = line.strip_prefix(HEADERS_MARKER) {
            let parsed: serde_json::Map<String, serde_json::Value> = serde_json::from_str(json)
                .map_err(|error| {
                    StreamError::ExtractionFailed(format!(
                        "yt-dlp returned invalid HTTP headers: {error}"
                    ))
                })?;
            headers = parsed
                .into_iter()
                .filter_map(|(name, value)| value.as_str().map(|value| (name, value.to_string())))
                .collect();
        } else if line.starts_with("https://") || line.starts_with("http://") {
            if stream_url.is_some() {
                return Err(StreamError::FormatUnavailable(
                    "yt-dlp selected separate audio and video streams".into(),
                ));
            }
            stream_url = Some(line);
        }
    }

    let url = stream_url.ok_or_else(|| {
        StreamError::ExtractionFailed("yt-dlp returned no valid stream URL".into())
    })?;
    Ok(StreamUrls {
        video: StreamSource {
            url: url.to_string(),
            headers,
        },
        audio: None,
    })
}

fn extract_with_ytdlp(
    url: &str,
    binary: &str,
    env: &HashMap<String, String>,
    common_args: &[String],
    strategy: PreviewStrategy,
) -> Result<StreamUrls, StreamError> {
    let args = build_preview_args(common_args, url, strategy);
    let (code, stdout, stderr) = match run_with_timeout(
        binary,
        &args,
        env,
        Duration::from_secs(timeouts::STREAM_EXTRACTION),
    ) {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!("preview extraction failed: {error}");
            return Err(StreamError::ExtractionFailed(
                "yt-dlp timed out or could not start".into(),
            ));
        }
    };

    if crate::diagnostics::is_youtube_block_error(&stderr) {
        tracing::warn!(
            "preview extraction blocked: {}",
            crate::diagnostics::summarize_error_detail(&stderr)
        );
        return Err(StreamError::AccessBlocked);
    }

    if code != 0 {
        let safe_stderr = crate::diagnostics::summarize_error_detail(&stderr);
        if crate::diagnostics::is_format_unavailable_error(&stderr) {
            return Err(StreamError::FormatUnavailable(safe_stderr));
        }
        tracing::warn!(
            "preview extraction failed (exit code {code}): {}",
            safe_stderr
        );
        return Err(StreamError::ExtractionFailed(safe_stderr));
    }

    parse_preview_output(&stdout).map_err(|error| {
        tracing::warn!("preview extraction returned unusable media metadata: {error:?}");
        error
    })
}

/// Try each strategy from `first` onwards until one extracts a stream.
/// Returns the stream plus the strategy that produced it, so the caller can
/// ask for the next strategy if playback still gets refused. When every
/// strategy fails, the last error wins: it comes from the most capable
/// fallback, so it best explains the failure to the user.
fn extract_with_strategies(
    url: &str,
    binary: &str,
    env: &HashMap<String, String>,
    common_args: &[String],
    first: PreviewStrategy,
) -> Result<(StreamUrls, PreviewStrategy), StreamError> {
    let strategies = preview_strategies(url);
    let start = strategies
        .iter()
        .position(|s| *s == first)
        .unwrap_or(strategies.len() - 1);
    let mut last_error = None;
    for strategy in &strategies[start..] {
        match extract_with_ytdlp(url, binary, env, common_args, *strategy) {
            Ok(streams) => return Ok((streams, *strategy)),
            Err(error) => {
                tracing::warn!("preview extraction with {strategy:?} failed: {error:?}");
                last_error = Some(error);
            }
        }
    }
    Err(last_error.expect("at least one preview strategy always runs"))
}

/// Resolves a single muxed preview stream, trying the strategy chain for
/// `url` starting at `first`. Local paths pass through unchanged; failures
/// are returned rather than attempting to play the original YouTube watch
/// page as if it were media.
pub fn extract_preview_from(
    url: &str,
    first: PreviewStrategy,
) -> Result<(StreamUrls, PreviewStrategy), StreamError> {
    if Path::new(url).exists() {
        let unchanged = StreamUrls {
            video: StreamSource {
                url: url.to_string(),
                headers: Vec::new(),
            },
            audio: None,
        };
        return Ok((unchanged, PreviewStrategy::Default));
    }

    let (binary, env, common) = {
        let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.get_yt_dlp_path(),
            cfg.get_env_with_bin_path(),
            cfg.get_yt_dlp_common_args(),
        )
    };
    let binary = binary.map_err(|error| {
        tracing::warn!("preview extraction unavailable: {error}");
        StreamError::ExtractionFailed("yt-dlp is unavailable".into())
    })?;

    // `-g` emits the direct media URL consumed by GStreamer.
    extract_with_strategies(url, &binary, &env, &common, first)
}

/// Resolves a preview stream using the full strategy chain for `url`.
pub fn extract_stream_urls(url: &str) -> Result<StreamUrls, StreamError> {
    let first = preview_strategies(url)[0];
    extract_preview_from(url, first).map(|(streams, _)| streams)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_selector_uses_the_stable_muxed_360p_format() {
        assert_eq!(
            PREVIEW_FORMAT_SELECTOR,
            "18/best[height<=360][vcodec!=none][acodec!=none][protocol^=http]/best[vcodec!=none][acodec!=none]/best"
        );
    }

    #[test]
    fn preview_uses_default_player_client_selection() {
        let args = build_preview_args(
            &["--cookies".into(), "/tmp/cookies.txt".into()],
            "url",
            PreviewStrategy::Default,
        );
        assert!(!args.iter().any(|arg| arg.contains("player_client=")));
        assert!(args.contains(&"-g".to_string()));
        assert!(args.contains(&"--print".to_string()));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-f" && pair[1] == PREVIEW_FORMAT_SELECTOR));
        assert!(args.ends_with(&[
            "--cookies".to_string(),
            "/tmp/cookies.txt".to_string(),
            "url".to_string()
        ]));
    }

    #[test]
    fn android_vr_strategy_forces_the_android_vr_client() {
        let args = build_preview_args(&[], "url", PreviewStrategy::AndroidVr);
        assert!(args.windows(2).any(|pair| {
            pair[0] == "--extractor-args" && pair[1] == "youtube:player_client=android_vr"
        }));
        assert_eq!(args.last().map(String::as_str), Some("url"));
    }

    #[test]
    fn youtube_tries_android_vr_first_other_sites_default_only() {
        assert_eq!(
            preview_strategies("https://www.youtube.com/watch?v=x"),
            [PreviewStrategy::AndroidVr, PreviewStrategy::Default]
        );
        assert_eq!(
            preview_strategies("https://music.youtube.com/watch?v=x"),
            [PreviewStrategy::AndroidVr, PreviewStrategy::Default]
        );
        assert_eq!(
            preview_strategies("https://youtu.be/x"),
            [PreviewStrategy::AndroidVr, PreviewStrategy::Default]
        );
        assert_eq!(
            preview_strategies("https://vimeo.com/123"),
            [PreviewStrategy::Default]
        );
    }

    #[test]
    fn next_strategy_walks_the_chain_and_stops() {
        let url = "https://www.youtube.com/watch?v=x";
        assert_eq!(
            PreviewStrategy::AndroidVr.next(url),
            Some(PreviewStrategy::Default)
        );
        assert_eq!(PreviewStrategy::Default.next(url), None);
        assert_eq!(PreviewStrategy::Default.next("https://vimeo.com/123"), None);
    }

    #[test]
    fn preview_output_contains_direct_url_and_selected_format_headers() {
        let output = format!(
            "{HEADERS_MARKER}{{\"User-Agent\":\"yt-dlp test agent\",\"Referer\":\"https://www.youtube.com/\"}}\nhttps://video.example/stream\n"
        );
        let streams = parse_preview_output(&output).unwrap();
        assert_eq!(streams.video.url, "https://video.example/stream");
        assert_eq!(
            streams.video.headers,
            vec![
                ("Referer".into(), "https://www.youtube.com/".into()),
                ("User-Agent".into(), "yt-dlp test agent".into())
            ]
        );
        assert!(streams.audio.is_none());
    }

    #[test]
    fn preview_output_rejects_missing_or_multiple_stream_urls() {
        assert_eq!(
            parse_preview_output(""),
            Err(StreamError::ExtractionFailed(
                "yt-dlp returned no valid stream URL".into()
            ))
        );
        assert_eq!(
            parse_preview_output("https://video.example/video\nhttps://video.example/audio"),
            Err(StreamError::FormatUnavailable(
                "yt-dlp selected separate audio and video streams".into()
            ))
        );
    }

    #[cfg(unix)]
    #[test]
    fn fake_ytdlp_emits_direct_url_and_headers_for_the_player() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let script_path = temp.path().join("yt-dlp");
        let args_path = temp.path().join("args.txt");
        std::fs::write(
            &script_path,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARGS_PATH\"\nprintf '%s\\n' '{}{{\"User-Agent\":\"test-agent\"}}'\nprintf '%s\\n' 'https://media.example/direct-stream'\n", HEADERS_MARKER),
        )
        .unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = HashMap::from([("ARGS_PATH".into(), args_path.to_string_lossy().into_owned())]);
        let streams = extract_with_ytdlp(
            "https://youtube.example/watch?v=test",
            script_path.to_str().unwrap(),
            &env,
            &[],
            PreviewStrategy::Default,
        )
        .unwrap();

        let args = std::fs::read_to_string(args_path).unwrap();
        assert!(args.lines().any(|arg| arg == "-g"));
        assert!(args.lines().any(|arg| arg == "--print"));
        assert!(args
            .lines()
            .any(|arg| arg == format!("{HEADERS_MARKER}%(http_headers)j")));
        assert!(args
            .lines()
            .any(|arg| arg == "https://youtube.example/watch?v=test"));
        assert_eq!(streams.video.url, "https://media.example/direct-stream");
        assert_eq!(
            streams.video.headers,
            vec![("User-Agent".into(), "test-agent".into())]
        );
    }

    #[cfg(unix)]
    fn fake_ytdlp_script(dir: &Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let script_path = dir.join("yt-dlp");
        std::fs::write(&script_path, body).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        script_path
    }

    #[cfg(unix)]
    #[test]
    fn chain_falls_through_to_default_when_android_vr_fails() {
        let temp = tempfile::tempdir().unwrap();
        // Fails for the android_vr client, succeeds for the default one.
        let script = fake_ytdlp_script(
            temp.path(),
            &format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                   case \"$arg\" in *android_vr*) echo 'ERROR: unavailable' >&2; exit 1;; esac\n\
                 done\n\
                 printf '%s\\n' '{HEADERS_MARKER}{{}}'\n\
                 printf '%s\\n' 'https://media.example/default-stream'\n"
            ),
        );
        let (streams, strategy) = extract_with_strategies(
            "https://www.youtube.com/watch?v=test",
            script.to_str().unwrap(),
            &HashMap::new(),
            &[],
            PreviewStrategy::AndroidVr,
        )
        .unwrap();
        assert_eq!(strategy, PreviewStrategy::Default);
        assert_eq!(streams.video.url, "https://media.example/default-stream");
    }

    #[cfg(unix)]
    #[test]
    fn chain_returns_last_error_when_every_strategy_fails() {
        let temp = tempfile::tempdir().unwrap();
        let script = fake_ytdlp_script(
            temp.path(),
            "#!/bin/sh\necho 'ERROR: HTTP Error 403: Forbidden' >&2\nexit 1\n",
        );
        let error = extract_with_strategies(
            "https://www.youtube.com/watch?v=test",
            script.to_str().unwrap(),
            &HashMap::new(),
            &[],
            PreviewStrategy::AndroidVr,
        )
        .unwrap_err();
        assert_eq!(error, StreamError::AccessBlocked);
    }

    #[test]
    fn local_file_is_returned_as_a_single_stream() {
        let stream = extract_stream_urls(env!("CARGO_MANIFEST_DIR"));
        let stream = stream.unwrap();
        assert!(stream.video.url.ends_with("bigtube-core"));
        assert!(stream.video.headers.is_empty());
        assert!(stream.audio.is_none());
    }

    #[test]
    fn access_block_markers_include_login_and_rate_limits() {
        assert!(crate::diagnostics::is_youtube_block_error(
            "playability status: LOGIN_REQUIRED"
        ));
        assert!(crate::diagnostics::is_youtube_block_error(
            "ERROR: [youtube] This video is unavailable"
        ));
        assert!(crate::diagnostics::is_youtube_block_error(
            "HTTP Error 403: Forbidden"
        ));
        assert!(crate::diagnostics::is_youtube_block_error(
            "HTTP Error 429: Too Many Requests"
        ));
        assert!(!crate::diagnostics::is_youtube_block_error(
            "Unable to download webpage: connection reset"
        ));
    }

    #[test]
    fn redacts_stream_urls_from_extractor_diagnostics() {
        assert_eq!(
            crate::diagnostics::summarize_error_detail(
                "ERROR: https://example.test/video?token=secret failed"
            ),
            "ERROR: [URL redacted] failed"
        );
    }
}

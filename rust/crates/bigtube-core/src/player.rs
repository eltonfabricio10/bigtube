//! Resolve a playable stream URL via yt-dlp, mirroring
//! `PlayerController._extract_stream_url`. Local files pass through unchanged.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::config;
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

fn build_preview_args(common_args: &[String], url: &str) -> Vec<String> {
    let mut args = vec![
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "-f".to_string(),
        PREVIEW_FORMAT_SELECTOR.to_string(),
        "--print".to_string(),
        format!("before_dl:{HEADERS_MARKER}%(http_headers)j"),
        "-g".to_string(),
    ];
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
) -> Result<StreamUrls, StreamError> {
    let args = build_preview_args(common_args, url);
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

/// Resolves a single muxed preview stream at the previously stable quality.
/// Local paths pass through unchanged; failures are returned rather than
/// attempting to play the original YouTube watch page as if it were media.
pub fn extract_stream_urls(url: &str) -> Result<StreamUrls, StreamError> {
    let unchanged = || StreamUrls {
        video: StreamSource {
            url: url.to_string(),
            headers: Vec::new(),
        },
        audio: None,
    };

    if Path::new(url).exists() {
        return Ok(unchanged());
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

    // Let yt-dlp select its best player clients, matching metadata lookup and
    // downloads. `-g` emits the direct media URL consumed by GStreamer.
    extract_with_ytdlp(url, &binary, &env, &common)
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
        let args = build_preview_args(&["--cookies".into(), "/tmp/cookies.txt".into()], "url");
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
        )
        .unwrap();

        let args = std::fs::read_to_string(args_path).unwrap();
        assert!(args.lines().any(|arg| arg == "-g"));
        assert!(args.lines().any(|arg| arg == "--print"));
        assert!(args
            .lines()
            .any(|arg| arg == format!("before_dl:{HEADERS_MARKER}%(http_headers)j")));
        assert!(args
            .lines()
            .any(|arg| arg == "https://youtube.example/watch?v=test"));
        assert_eq!(streams.video.url, "https://media.example/direct-stream");
        assert_eq!(
            streams.video.headers,
            vec![("User-Agent".into(), "test-agent".into())]
        );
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

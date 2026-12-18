//! Resolve a playable preview stream via yt-dlp. Local files pass through
//! unchanged.
//!
//! YouTube previews use the `visionos` player client with separate adaptive
//! video (<=480p H.264) and audio (m4a) streams. Measured 2026-12-17 on a
//! real video, this is the one source the CDN actually serves end to end:
//! the default clients' video URLs are refused with HTTP 403 from the first
//! byte (PO-token enforcement), and the `android_vr` muxed stream stops
//! after the first ~4 MiB. There is deliberately no fallback chain — if the
//! best source is refused, the weaker ones were measured refused too, so
//! the failure is reported to the user instead of retried pointlessly.
//! googlevideo URLs additionally go through [`crate::preview_proxy`],
//! because the CDN only serves bounded ranges and GStreamer asks open-ended.
//!
//! Other sites keep the previous single muxed-stream behaviour.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::config;
use crate::helpers::is_youtube_url;
use crate::process::run_with_timeout;
use crate::validators::timeouts;

/// Separate adaptive streams for YouTube, served by the visionos client.
const YOUTUBE_PREVIEW_SELECTOR: &str = "bv[height<=480][vcodec^=avc1][protocol^=http]+ba[ext=m4a][protocol^=http]/bv[height<=480][protocol^=http]+ba[protocol^=http]";
/// Single muxed stream for every other site.
const MUXED_PREVIEW_SELECTOR: &str =
    "18/best[height<=360][vcodec!=none][acodec!=none][protocol^=http]/best[vcodec!=none][acodec!=none]/best";
/// One line per selected format: format id, HTTP headers as JSON, stream URL.
const PREVIEW_PRINT_TEMPLATE: &str = "%(format_id)s\t%(http_headers)j\t%(url)s";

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
    let youtube = is_youtube_url(url);
    let mut args = vec![
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "-f".to_string(),
        if youtube {
            YOUTUBE_PREVIEW_SELECTOR.to_string()
        } else {
            MUXED_PREVIEW_SELECTOR.to_string()
        },
        "--print".to_string(),
        PREVIEW_PRINT_TEMPLATE.to_string(),
    ];
    if youtube {
        args.push("--extractor-args".to_string());
        args.push("youtube:player_client=visionos".to_string());
    }
    args.extend_from_slice(common_args);
    args.push(url.to_string());
    args
}

fn parse_preview_output(output: &str) -> Result<StreamUrls, StreamError> {
    let mut sources = Vec::new();
    for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mut fields = line.splitn(3, '\t');
        let (_format_id, headers_json, url) = match (fields.next(), fields.next(), fields.next()) {
            (Some(id), Some(headers), Some(url)) => (id, headers, url),
            _ => continue,
        };
        if !url.starts_with("https://") && !url.starts_with("http://") {
            continue;
        }
        let parsed: serde_json::Map<String, serde_json::Value> = serde_json::from_str(headers_json)
            .map_err(|error| {
                StreamError::ExtractionFailed(format!(
                    "yt-dlp returned invalid HTTP headers: {error}"
                ))
            })?;
        let headers = parsed
            .into_iter()
            .filter_map(|(name, value)| value.as_str().map(|v| (name, v.to_string())))
            .collect();
        sources.push(StreamSource {
            url: url.to_string(),
            headers,
        });
    }
    match sources.len() {
        0 => Err(StreamError::ExtractionFailed(
            "yt-dlp returned no valid stream URL".into(),
        )),
        1 => Ok(StreamUrls {
            video: sources.into_iter().next().unwrap(),
            audio: None,
        }),
        // yt-dlp prints the selected formats in selector order: video, audio.
        2 => {
            let mut sources = sources.into_iter();
            Ok(StreamUrls {
                video: sources.next().unwrap(),
                audio: sources.next(),
            })
        }
        _ => Err(StreamError::FormatUnavailable(
            "yt-dlp selected more than two preview streams".into(),
        )),
    }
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
        tracing::warn!("preview extraction failed (exit code {code}): {safe_stderr}");
        return Err(StreamError::ExtractionFailed(safe_stderr));
    }

    parse_preview_output(&stdout).map_err(|error| {
        tracing::warn!("preview extraction returned unusable media metadata: {error:?}");
        error
    })
}

/// Resolves the preview stream for `url`: visionos adaptive video+audio for
/// YouTube, a single muxed stream elsewhere. Local paths pass through
/// unchanged; failures are returned rather than attempting to play the
/// original watch page as if it were media.
pub fn extract_stream_urls(url: &str) -> Result<StreamUrls, StreamError> {
    if Path::new(url).exists() {
        return Ok(StreamUrls {
            video: StreamSource {
                url: url.to_string(),
                headers: Vec::new(),
            },
            audio: None,
        });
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

    extract_with_ytdlp(url, &binary, &env, &common)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_preview_uses_visionos_adaptive_streams() {
        let args = build_preview_args(&[], "https://www.youtube.com/watch?v=x");
        assert!(args.windows(2).any(|pair| {
            pair[0] == "--extractor-args" && pair[1] == "youtube:player_client=visionos"
        }));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-f" && pair[1] == YOUTUBE_PREVIEW_SELECTOR));
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://www.youtube.com/watch?v=x")
        );
    }

    #[test]
    fn other_sites_keep_the_muxed_selector_without_a_forced_client() {
        let args = build_preview_args(
            &["--cookies".into(), "/tmp/cookies.txt".into()],
            "https://vimeo.com/123",
        );
        assert!(!args.iter().any(|arg| arg.contains("player_client=")));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-f" && pair[1] == MUXED_PREVIEW_SELECTOR));
        assert!(args.ends_with(&[
            "--cookies".to_string(),
            "/tmp/cookies.txt".to_string(),
            "https://vimeo.com/123".to_string()
        ]));
    }

    #[test]
    fn preview_output_parses_separate_video_and_audio() {
        let output = "135\t{\"User-Agent\":\"agent\"}\thttps://rr.googlevideo.com/video\n\
                      140\t{\"User-Agent\":\"agent\"}\thttps://rr.googlevideo.com/audio\n";
        let streams = parse_preview_output(output).unwrap();
        assert_eq!(streams.video.url, "https://rr.googlevideo.com/video");
        assert_eq!(
            streams.audio.unwrap().url,
            "https://rr.googlevideo.com/audio"
        );
    }

    #[test]
    fn preview_output_parses_a_single_muxed_stream() {
        let output = "18\t{\"Referer\":\"https://example.com/\"}\thttps://media.example/stream\n";
        let streams = parse_preview_output(output).unwrap();
        assert_eq!(streams.video.url, "https://media.example/stream");
        assert_eq!(
            streams.video.headers,
            vec![("Referer".into(), "https://example.com/".into())]
        );
        assert!(streams.audio.is_none());
    }

    #[test]
    fn preview_output_rejects_missing_stream_urls() {
        assert_eq!(
            parse_preview_output(""),
            Err(StreamError::ExtractionFailed(
                "yt-dlp returned no valid stream URL".into()
            ))
        );
    }

    #[cfg(unix)]
    #[test]
    fn fake_ytdlp_emits_video_and_audio_for_the_player() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let script_path = temp.path().join("yt-dlp");
        let args_path = temp.path().join("args.txt");
        std::fs::write(
            &script_path,
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" > \"$ARGS_PATH\"\n\
             printf '135\\t{\"User-Agent\":\"test-agent\"}\\thttps://rr.googlevideo.com/video\\n'\n\
             printf '140\\t{\"User-Agent\":\"test-agent\"}\\thttps://rr.googlevideo.com/audio\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = HashMap::from([("ARGS_PATH".into(), args_path.to_string_lossy().into_owned())]);
        let streams = extract_with_ytdlp(
            "https://www.youtube.com/watch?v=test",
            script_path.to_str().unwrap(),
            &env,
            &[],
        )
        .unwrap();

        let args = std::fs::read_to_string(args_path).unwrap();
        assert!(args
            .lines()
            .any(|arg| arg == "youtube:player_client=visionos"));
        assert!(args.lines().any(|arg| arg == PREVIEW_PRINT_TEMPLATE));
        assert_eq!(streams.video.url, "https://rr.googlevideo.com/video");
        assert_eq!(
            streams.audio.unwrap().url,
            "https://rr.googlevideo.com/audio"
        );
    }

    #[test]
    fn local_file_is_returned_as_a_single_stream() {
        let stream = extract_stream_urls(env!("CARGO_MANIFEST_DIR")).unwrap();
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

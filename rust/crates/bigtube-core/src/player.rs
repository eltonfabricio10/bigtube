//! Preview playback errors reported to the UI.
//!
//! Playback itself is libmpv in the GUI crate, resolving web URLs
//! through mpv's ytdl hook. The old visionos extraction and
//! bounded-range proxy were cancelled 2026-12-28 after googlevideo
//! refused the second chunk with HTTP 403, killing audio and video.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamError {
    AccessBlocked,
    FormatUnavailable(String),
    ExtractionFailed(String),
}

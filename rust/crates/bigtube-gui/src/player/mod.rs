//! libmpv player.
//!
//! mpv renders into a `GtkGLArea` through its OpenGL render API; the same
//! surface moves between the bottom bar miniature and the detachable video
//! window. The bottom player bar holds the transport controls, mirroring
//! the Python `control_box`: thumbnail, title + artist, prev/play/stop/next,
//! current time / seek / total time, volume, and a video-window toggle.
//! Web URLs go straight to mpv, whose ytdl hook resolves them through
//! the app's yt-dlp (the big-multimedia way). Our own visionos
//! extraction plus a bounded-range proxy took HTTP 403 on the second
//! chunk and killed audio and video (measured 2026-12-28); the proxy
//! was cancelled by decision that night.
//!
//! Engine history: the Python original could not embed mpv in GTK on
//! Wayland, so the port used GStreamer; that pipeline's seek, stale-bus
//! and source-lifetime failures (2026-12-27) are what this replaces.
//!
//! Playback is queue-based: `play_queue` seeds a list and an index; prev/next and
//! end-of-stream walk the queue.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use gtk::prelude::WidgetExt;

use bigtube_core::player::StreamError;
use serde_json::json;

use crate::i18n::tr;
use crate::mpv::{self, Event as MpvEvent, Mpv};
use crate::objects::NowPlaying;

mod build;
mod harness;
mod helpers;

pub use build::build;

use helpers::{
    fmt_time, is_video_ext, normalize_music_url, persist_setting, to_uri, video_window_size,
    PIP_MIN_HEIGHT, PIP_MIN_WIDTH,
};

#[derive(Clone, Default)]
pub struct QueueItem {
    pub url: String,
    pub title: String,
    pub artist: String,
    pub thumbnail: String,
    pub is_local: bool,
    pub is_video: bool,
}

/// What happens when a track reaches its natural end.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum RepeatMode {
    /// Stop at the end of the queue (default).
    Off,
    /// Cycle back to the first item at the end of the queue.
    All,
    /// Replay the current track forever.
    One,
}

impl RepeatMode {
    fn from_config(s: &str) -> Self {
        match s {
            "all" => Self::All,
            "one" => Self::One,
            _ => Self::Off,
        }
    }
    fn as_config(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::All => "all",
            Self::One => "one",
        }
    }
}

pub struct Player {
    pub(super) mpv: Rc<Mpv>,
    // The single GL surface mpv renders into; reparented between the
    // bottom-bar miniature and the video window overlay.
    pub(super) gl_area: gtk::GLArea,
    pub(super) thumb_clamp: gtk::ScrolledWindow,
    pub(super) thumb: gtk::Image,
    pub(super) title_lbl: gtk::Label,
    pub(super) artist_lbl: gtk::Label,
    pub(super) btn_play: gtk::Button,
    pub(super) btn_prev: gtk::Button,
    pub(super) btn_next: gtk::Button,
    btn_back10: gtk::Button,
    btn_fwd10: gtk::Button,
    pub(super) btn_stop: gtk::Button,
    pub(super) spinner: gtk::DrawingArea,
    pub(super) scale: gtk::Scale,
    pub(super) time_cur: gtk::Label,
    pub(super) time_tot: gtk::Label,
    #[allow(dead_code)]
    pub(super) thumb_stack: gtk::Overlay,
    pub(super) video_available: Cell<bool>,
    // True once real video frames are flowing — until then we keep the
    // thumbnail visible instead of the black, frame-less video surface.
    pub(super) showing_frames: Cell<bool>,
    pub(super) volume: gtk::MenuButton,
    // Cycles Off → All → One; icon/active state reflect the current mode.
    pub(super) btn_repeat: gtk::ToggleButton,
    pub(super) video_window: adw::Window,
    pub(super) pip_window: adw::Window,
    pub(super) pip_size: Cell<(i32, i32)>,
    pub(super) pip_size_timer: RefCell<Option<glib::SourceId>>,
    pub(super) video_content: gtk::WindowHandle,
    pub(super) video_header: adw::HeaderBar,
    pub(super) parent_window: adw::ApplicationWindow,
    pub(super) pip_active: Cell<bool>,
    pub(super) pip_restore_visible: Cell<bool>,
    // Overlay controls inside the detachable video window (mirror of the bar).
    pub(super) video_toolbar: adw::ToolbarView,
    pub(super) video_overlay: gtk::Overlay,
    pub(super) ov_prev: gtk::Button,
    pub(super) ov_play: gtk::Button,
    pub(super) ov_next: gtk::Button,
    ov_back10: gtk::Button,
    ov_fwd10: gtk::Button,
    pub(super) ov_return: gtk::Button,
    pub(super) ov_close: gtk::Button,
    pub(super) ov_fs: gtk::Button,
    pub(super) ov_scale: gtk::Scale,
    pub(super) ov_cur: gtk::Label,
    pub(super) ov_tot: gtk::Label,
    pub(super) ov_volume: gtk::MenuButton,
    pub(super) ov_reveal: gtk::Revealer,
    pub(super) ov_box: gtk::Box,
    // Bumped on each pointer motion; a scheduled auto-hide only fires if it
    // still matches (i.e. no motion happened in between).
    pub(super) autohide_gen: Cell<u64>,
    // Briefly true right after auto-hiding: swallows the synthetic motion event
    // that blanking the cursor itself emits, so it doesn't immediately un-hide
    // (which caused the pointer to flicker).
    pub(super) suppress_motion: Cell<bool>,
    // True while the overlay volume slider popup is open: the pointer is then on
    // the popup's own surface (no window motion), so the auto-hide must NOT fire
    // and pull the bar — and the slider — out from under the user.
    pub(super) ov_menu_open: Cell<bool>,
    // Bumped on each seek-bar movement; only the last scheduled seek fires,
    // so dragging the thumb does not flush-seek the pipeline dozens of
    // times (measured 2026-12-18: the thumb bounced straight back, the
    // pipeline errored and the player skipped to the next track).
    pub(super) duration: Rc<Cell<f64>>,
    // Accumulated seek target while clicks keep coming; only the
    // settled target fires, so rapid +-10 clicks do not restart the
    // pipeline on every click (measured 2026-12-18: repeated clicks
    // errored and skipped tracks).
    pub(super) pending_seek: Cell<Option<f64>>,
    pub(super) seek_gen: Cell<u64>,
    pub(super) token: Arc<AtomicU64>,
    pub(super) thumb_token: Arc<AtomicU64>,
    pub(super) queue: RefCell<Vec<QueueItem>>,
    pub(super) index: Cell<usize>,
    // True while the user has explicitly paused, so buffering doesn't auto-resume.
    pub(super) paused_by_user: Cell<bool>,
    // Consecutive stream errors with no successful playback in between. Lets us
    // skip a broken track (e.g. an expired URL that errors instead of ending
    // cleanly) without looping forever when every item fails.
    pub(super) error_streak: Cell<usize>,
    // True only while the current item's stream is actually started.
    // Bus EOS/Error messages queued by the PREVIOUS item (pipeline set to
    // Null, sources removed) must not advance the queue: with video+audio
    // sources that was 2-3 stale messages skipping the first tracks of a
    // Play All (reported 2026-12-27).
    pub(super) stream_active: Cell<bool>,
    // True from present_video_window until hide: the GL surface belongs
    // in the overlay. Explicit, because is_visible() during the show
    // signal is not reliable on Wayland and the window opened black
    // with the surface still in the miniature (reported 2026-12-28).
    pub(super) video_window_open: Cell<bool>,
    // Current load, for reloading after the GL surface moves between
    // miniature and video window: reparenting frees mpv's render
    // context and kills the stream, so the item is reloaded at the
    // same position once the surface realizes again (2026-12-28).
    pub(super) current_load: RefCell<Option<(String, Option<String>)>>,
    pub(super) reload_pending: Cell<bool>,
    pub(super) reload_pos: Cell<f64>,
    pub(super) reload_after: Cell<Option<std::time::Instant>>,
    // Observable "current track" handle that result rows watch to highlight the
    // row being played.
    pub(super) now_playing: NowPlaying,
    // End-of-track behaviour (persisted as "player_repeat").
    pub(super) repeat_mode: Cell<RepeatMode>,
    pub(super) on_stream_error: Rc<dyn Fn(StreamError)>,
}

/// Build the player and its bottom bar widget, or `None` when libmpv is
/// unavailable. A missing video stack must NOT take down the whole app
/// (downloads/conversion still work) — every caller already treats the
/// player as optional, so we just disable playback and skip the bar.
impl Player {
    pub(super) fn present_video_window(&self) {
        let size = video_window_size(self.parent_window.width(), self.parent_window.height());
        self.video_window.set_default_size(size.0, size.1);
        // Move the GL surface into the overlay BEFORE presenting: relying
        // on the show signal + is_visible() left it in the miniature on
        // Wayland and the window opened black (reported 2026-12-28).
        self.video_window_open.set(true);
        self.update_inline();
        self.video_window.present();
        self.gl_area.queue_resize();
        self.gl_area.queue_render();
    }

    pub(crate) fn set_pip_size_preference(&self, size: (i32, i32)) {
        let size = (size.0.max(PIP_MIN_WIDTH), size.1.max(PIP_MIN_HEIGHT));
        self.pip_size.set(size);
        self.pip_window.set_default_size(size.0, size.1);
        persist_setting("player_pip_size", json!([size.0, size.1]));
    }

    /// The shared "current track" handle (clone is cheap — it's a GObject).
    /// Result rows watch this to highlight the row that's playing.
    pub fn now_playing(&self) -> NowPlaying {
        self.now_playing.clone()
    }

    /// Set the play/pause glyph on both the bottom bar and the overlay button,
    /// and mirror the playing state on the shared handle so result rows can show
    /// the same glyph on the active track.
    fn set_play_icon(&self, icon: &str) {
        self.btn_play.set_icon_name(icon);
        self.ov_play.set_icon_name(icon);
        self.now_playing.set_playing(icon.contains("pause"));
    }

    /// Reveal the video-window overlay controls + header + pointer, then schedule
    /// an auto-hide. The pointer and the overlay control bar auto-hide in every
    /// window state (windowed, maximized, fullscreen); the title bar only hides
    /// in fullscreen — windowed and maximized keep it.
    pub(super) fn show_controls(self: &Rc<Self>) {
        // Ignore the synthetic motion event emitted while blanking the cursor.
        if self.suppress_motion.get() {
            return;
        }
        self.ov_reveal.set_reveal_child(true);
        // PiP stays borderless: never reveal the internal top bar while active.
        self.video_toolbar
            .set_reveal_top_bars(!self.pip_active.get());
        // Restore the default pointer on the overlay that's directly under it.
        self.video_overlay.set_cursor(None);
        self.video_window.set_cursor(None);
        self.gl_area.set_cursor(None);
        let gen = self.autohide_gen.get().wrapping_add(1);
        self.autohide_gen.set(gen);
        let this = self.clone();
        glib::timeout_add_local(Duration::from_secs(2), move || {
            // Only hide if no motion happened since (gen unchanged).
            if this.autohide_gen.get() != gen {
                return glib::ControlFlow::Break;
            }
            // Don't hide while the volume slider popup is open — closing it
            // (unmap) restarts this cycle, so the bar hides shortly after.
            if this.ov_menu_open.get() {
                return glib::ControlFlow::Break;
            }
            this.ov_reveal.set_reveal_child(false);
            // Controls, embedded title and cursor hide together when
            // the mouse stops, in every window state (product decision
            // 2026-12-28, like big-multimedia); motion brings them back.
            this.video_toolbar.set_reveal_top_bars(false);
            // Suppress motion BEFORE blanking the cursor to avoid synthetic events
            // from immediately un-hiding the controls in a loop.
            this.suppress_motion.set(true);
            let blank = gtk::gdk::Cursor::from_name("none", None);
            this.video_overlay.set_cursor(blank.as_ref());
            this.video_window.set_cursor(blank.as_ref());
            this.gl_area.set_cursor(blank.as_ref());
            let that = this.clone();
            glib::timeout_add_local(Duration::from_millis(350), move || {
                that.suppress_motion.set(false);
                glib::ControlFlow::Break
            });
            glib::ControlFlow::Break
        });
    }

    /// Play a single remote item (resolved via yt-dlp), as a one-item queue.
    pub fn play(self: &Rc<Self>, url: &str, title: &str, artist: &str, thumbnail: &str) {
        if url.is_empty() {
            return;
        }
        self.play_queue(
            vec![QueueItem {
                url: url.to_string(),
                title: title.to_string(),
                artist: artist.to_string(),
                thumbnail: thumbnail.to_string(),
                is_local: false,
                is_video: true,
            }],
            0,
        );
    }

    /// Play a local file directly (no yt-dlp), as a one-item queue.
    pub fn play_local(self: &Rc<Self>, path: &str, title: &str, artist: &str) {
        if path.is_empty() {
            return;
        }
        let is_video = is_video_ext(path);
        self.play_queue(
            vec![QueueItem {
                url: path.to_string(),
                title: title.to_string(),
                artist: artist.to_string(),
                thumbnail: String::new(),
                is_local: true,
                is_video,
            }],
            0,
        );
    }

    /// Seed the queue and start playing `start`.
    pub fn play_queue(self: &Rc<Self>, items: Vec<QueueItem>, start: usize) {
        if items.is_empty() {
            return;
        }
        // Fresh user-initiated playback: forget any prior error streak.
        self.error_streak.set(0);
        let start = start.min(items.len() - 1);
        self.queue.replace(items);
        self.play_index(start);
    }

    pub(super) fn play_index(self: &Rc<Self>, i: usize) {
        let item = {
            let q = self.queue.borrow();
            match q.get(i) {
                Some(it) => it.clone(),
                None => return,
            }
        };
        self.index.set(i);
        self.set_controls_enabled(true);
        // Publish the current track so result rows highlight the active one.
        self.now_playing.set_url(item.url.as_str());
        // New item: keep the thumbnail until fresh frames arrive.
        self.showing_frames.set(false);

        let shown_title = if item.title.is_empty() {
            tr("Unknown Title")
        } else {
            item.title.clone()
        };
        self.title_lbl.set_text(&shown_title);
        // The detachable video window mirrors the playing item's name.
        self.video_window.set_title(Some(&shown_title));
        self.load_thumbnail(&item.thumbnail);

        // Audio-only items (e.g. YouTube Music) can't open the video window.
        self.set_video_enabled(item.is_video);

        self.token.fetch_add(1, Ordering::SeqCst);
        self.stream_active.set(false);
        // Stop the previous stream NOW so the switch is clean.
        self.mpv.stop();

        // Reset the time/seek display so it doesn't show the previous video's
        // position until the new one's position updates.
        self.duration.set(0.0);
        self.scale.set_value(0.0);
        self.time_cur.set_text(&fmt_time(0.0));
        self.time_tot.set_text("--:--");
        self.ov_scale.set_value(0.0);
        self.ov_cur.set_text(&fmt_time(0.0));
        self.ov_tot.set_text("--:--");

        let shown_artist = if item.artist.is_empty() {
            tr("Unknown Artist")
        } else {
            item.artist.clone()
        };
        self.artist_lbl.set_text(&shown_artist);
        if !item.is_local {
            self.set_loading(true);
        }
        // Local path or web URL alike: mpv opens it directly, resolving
        // web URLs through its ytdl hook.
        self.start_stream(&item.url, None);
    }

    /// Toggle the buffering spinner (replaces the play button while loading).
    fn set_loading(&self, loading: bool) {
        self.btn_play.set_visible(!loading);
        self.spinner.set_visible(loading);
        if loading {
            crate::app::widgets::spinner_start(&self.spinner);
        } else {
            crate::app::widgets::spinner_stop(&self.spinner);
        }
    }

    /// Load a local path or web URL into mpv and play. Web URLs are
    /// resolved by mpv's ytdl hook; `audio_url` adds a separate audio
    /// stream in the same load.
    fn start_stream(&self, url: &str, audio_url: Option<&str>) {
        self.paused_by_user.set(false);
        self.pending_seek.set(None);
        // vo=libmpv drops the file if no render context exists yet; the
        // miniature starts on the thumbnail, so realize explicitly.
        self.gl_area.realize();
        let video_uri = to_uri(&normalize_music_url(url));
        let audio_uri = audio_url.map(to_uri);
        self.mpv.set_flag("pause", false);
        let rc = self.mpv.load(&video_uri, audio_uri.as_deref());
        if rc < 0 {
            tracing::warn!("mpv loadfile refused: {}", mpv::error_string(rc));
            self.set_loading(false);
            return;
        }
        self.current_load
            .replace(Some((url.to_string(), audio_url.map(str::to_string))));
        self.stream_active.set(true);
        self.set_play_icon("bigtube-media-playback-pause-symbolic");
        self.gl_area.queue_render();
    }

    /// React to mpv events. End-of-file advances the queue; an error
    /// skips to the next track. `stop` end-files are our own switches
    /// and never advance anything.
    fn drain_mpv_events(self: &Rc<Self>) {
        if self.reload_pending.get()
            && self.gl_area.is_realized()
            && self
                .reload_after
                .get()
                .is_some_and(|t| std::time::Instant::now() >= t)
        {
            self.reload_pending.set(false);
            if let Some((url, audio)) = self.current_load.borrow().clone() {
                let pos = self.reload_pos.get();
                self.mpv.set_property("start", &format!("{pos:.3}"));
                let rc = self.mpv.load(
                    &to_uri(&normalize_music_url(&url)),
                    audio.as_deref().map(to_uri).as_deref(),
                );
                self.mpv.set_property("start", "none");
                if rc >= 0 {
                    self.stream_active.set(true);
                }
            }
        }
        for event in self.mpv.drain_events() {
            match event {
                MpvEvent::FileLoaded => {
                    self.set_loading(false);
                    if self.video_available.get() {
                        self.showing_frames.set(true);
                        self.update_inline();
                    }
                    self.gl_area.queue_render();
                }
                MpvEvent::PlaybackRestart => {
                    self.set_loading(false);
                    self.gl_area.queue_render();
                }
                MpvEvent::EndFile { reason, error } => match reason {
                    mpv::END_FILE_EOF => {
                        if !self.stream_active.replace(false) {
                            continue;
                        }
                        if !self.advance_after_eos() {
                            self.stop();
                        }
                    }
                    mpv::END_FILE_ERROR => {
                        if self.reload_pending.get() {
                            // Our own reparent freed the render context;
                            // the reload above restarts the same item.
                            continue;
                        }
                        if !self.stream_active.replace(false) {
                            continue;
                        }
                        tracing::error!("mpv stream error: {}", mpv::error_string(error));
                        (self.on_stream_error)(StreamError::ExtractionFailed(mpv::error_string(
                            error,
                        )));
                        self.handle_stream_error();
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    /// Seek-bar drag: settle, then seek to the fraction of duration.
    pub(super) fn request_seek_fraction(self: &Rc<Self>, fraction: f64) {
        let duration = self.duration.get();
        if duration <= 0.0 {
            return;
        }
        let target = (fraction.clamp(0.0, 1.0) * duration).max(0.0);
        self.pending_seek.set(Some(target));
        let gen = self.seek_gen.get().wrapping_add(1);
        self.seek_gen.set(gen);
        let player = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(350), move || {
            if player.seek_gen.get() != gen {
                return;
            }
            player.pending_seek.set(None);
            player.do_seek(target);
        });
    }

    fn prev(self: &Rc<Self>) {
        let len = self.queue.borrow().len();
        if len == 0 {
            return;
        }
        // User navigation: don't count earlier auto-skip errors against this.
        self.error_streak.set(0);
        let i = self.index.get();
        // Cyclic: wrap to the end from the first item.
        let prev = if i == 0 { len - 1 } else { i - 1 };
        self.play_index(prev);
    }

    fn next(self: &Rc<Self>) {
        let len = self.queue.borrow().len();
        if len == 0 {
            return;
        }
        // User navigation: don't count earlier auto-skip errors against this.
        self.error_streak.set(0);
        let i = self.index.get();
        self.play_index((i + 1) % len);
    }

    /// A stream errored (e.g. an expired URL that fails instead of ending
    /// cleanly). Skip to the next track like a playlist would — but if every
    /// item in the queue has failed in a row, give up and stop.
    fn handle_stream_error(self: &Rc<Self>) {
        let len = self.queue.borrow().len();
        // Nothing useful to skip to (single item would just retry the same one).
        if len <= 1 {
            self.error_streak.set(0);
            self.stop();
            return;
        }
        let streak = self.error_streak.get() + 1;
        if streak >= len {
            self.error_streak.set(0);
            self.stop();
            return;
        }
        self.error_streak.set(streak);
        let i = self.index.get();
        self.play_index((i + 1) % len);
    }

    /// Apply a repeat mode: sync the button's icon/active state + tooltip, and
    /// (on user action) persist it as `player_repeat`.
    fn set_repeat_mode(&self, mode: RepeatMode, persist: bool) {
        self.repeat_mode.set(mode);
        let (icon, active, tip) = match mode {
            RepeatMode::Off => (
                "bigtube-media-playlist-repeat-symbolic",
                false,
                tr("Repeat: off"),
            ),
            RepeatMode::All => (
                "bigtube-media-playlist-repeat-symbolic",
                true,
                tr("Repeat: all"),
            ),
            RepeatMode::One => (
                "bigtube-media-playlist-repeat-once-symbolic",
                true,
                tr("Repeat: current track"),
            ),
        };
        self.btn_repeat.set_icon_name(icon);
        self.btn_repeat.set_active(active);
        self.btn_repeat.set_tooltip_text(Some(&tip));
        crate::app::a11y_label(&self.btn_repeat, &tip);
        if persist {
            persist_setting("player_repeat", json!(mode.as_config()));
        }
    }

    /// Advance after EOS according to the repeat mode: Off stops at the end of
    /// the queue, All cycles back to the start, One replays the current track.
    /// Returns false when playback should stop instead.
    fn advance_after_eos(self: &Rc<Self>) -> bool {
        let len = self.queue.borrow().len();
        if len == 0 {
            return false;
        }
        // Clean end means the track played fine — reset the error streak.
        self.error_streak.set(0);
        let i = self.index.get();
        match self.repeat_mode.get() {
            RepeatMode::One => {
                self.play_index(i);
                true
            }
            RepeatMode::All => {
                self.play_index((i + 1) % len);
                true
            }
            RepeatMode::Off => {
                let next = i + 1;
                if next < len {
                    self.play_index(next);
                    true
                } else {
                    false
                }
            }
        }
    }

    pub(crate) fn minimize_to_picture_in_picture(self: &Rc<Self>) {
        if !self.video_available.get() || self.pip_active.get() {
            return;
        }

        self.pip_restore_visible.set(self.video_window.is_visible());
        let restore_visible = self.pip_restore_visible.get();
        self.pip_active.set(true);
        self.set_pip_control_mode(true);
        self.video_header.set_visible(false);
        self.video_toolbar.set_reveal_top_bars(false);
        self.ov_fs.set_visible(false);
        if restore_visible {
            self.video_window.set_visible(false);
        }
        self.video_window.set_content(None::<&gtk::Widget>);
        self.pip_window.set_content(Some(&self.video_content));
        // This is the PiP window's first map; its default size now determines
        // the compact initial geometry instead of reusing the video window's.
        self.pip_window
            .set_size_request(PIP_MIN_WIDTH, PIP_MIN_HEIGHT);
        let (pip_width, pip_height) = self.pip_size.get();
        self.pip_window.set_default_size(pip_width, pip_height);
        self.pip_window.present();
        self.start_pip_size_tracking();
        self.show_controls();
    }

    pub(crate) fn restore_from_picture_in_picture(self: &Rc<Self>) {
        self.leave_picture_in_picture(true);
    }

    pub(crate) fn is_picture_in_picture_active(&self) -> bool {
        self.pip_active.get()
    }

    pub(crate) fn shutdown(&self) {
        self.save_pip_size();
        self.stop_pip_size_tracking();
        self.pip_window.set_opacity(1.0);
        self.pip_active.set(false);
        self.pip_restore_visible.set(false);
        self.pip_window.set_visible(false);
        self.video_window.set_visible(false);
        self.stop();
    }

    fn leave_picture_in_picture(self: &Rc<Self>, present_video_window: bool) {
        self.save_pip_size();
        self.stop_pip_size_tracking();
        self.pip_window.set_opacity(1.0);
        if !self.pip_active.replace(false) {
            return;
        }
        let restore_visible = self.pip_restore_visible.replace(false);
        self.set_pip_control_mode(false);
        self.pip_window.set_visible(false);
        self.pip_window.set_content(None::<&gtk::Widget>);
        self.video_window.set_content(Some(&self.video_content));
        self.video_header.set_visible(true);
        self.video_toolbar.set_reveal_top_bars(true);
        self.ov_fs.set_visible(true);
        self.update_inline();
        if present_video_window && restore_visible {
            self.present_video_window();
        }
    }

    fn start_pip_size_tracking(self: &Rc<Self>) {
        self.stop_pip_size_tracking();
        let player = Rc::downgrade(self);
        let timer = glib::timeout_add_local(Duration::from_millis(400), move || {
            let Some(player) = player.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !player.pip_active.get() {
                return glib::ControlFlow::Break;
            }
            player.save_pip_size();
            glib::ControlFlow::Continue
        });
        self.pip_size_timer.replace(Some(timer));
    }

    fn stop_pip_size_tracking(&self) {
        if let Some(timer) = self.pip_size_timer.borrow_mut().take() {
            timer.remove();
        }
    }

    fn save_pip_size(&self) {
        if !self.pip_window.is_mapped() {
            return;
        }
        let size = (self.pip_window.width(), self.pip_window.height());
        if size.0 < PIP_MIN_WIDTH || size.1 < PIP_MIN_HEIGHT {
            return;
        }
        if self.pip_size.replace(size) != size {
            persist_setting("player_pip_size", json!([size.0, size.1]));
        }
    }

    /// Enable prev/next whenever there's more than one item (cyclic).
    fn update_nav(&self) {
        let many = self.queue.borrow().len() > 1;
        self.btn_prev.set_sensitive(many);
        self.btn_next.set_sensitive(many);
        self.ov_prev.set_sensitive(many);
        self.ov_next.set_sensitive(many);
    }

    fn set_pip_control_mode(&self, active: bool) {
        self.ov_box.set_halign(if active {
            gtk::Align::Center
        } else {
            gtk::Align::Fill
        });
        self.ov_box.set_hexpand(!active);
        self.ov_cur.set_visible(!active);
        self.ov_scale.set_visible(!active);
        self.ov_tot.set_visible(!active);
        self.ov_volume.set_visible(!active);
        self.ov_fs.set_visible(!active);
        self.ov_return.set_visible(active);
        self.ov_close.set_visible(active);
    }

    /// Show the inline video for video items; fall back to the thumbnail (and
    /// close the big window) for audio-only items.
    fn set_video_enabled(&self, enabled: bool) {
        self.video_available.set(enabled);
        if !enabled {
            if self.pip_active.get() {
                self.pip_window.set_visible(false);
            } else {
                self.video_window.set_visible(false);
            }
        }
        self.update_inline();
    }

    /// Refresh whether the miniature shows the live video or the thumbnail. Shows
    /// the live video only once frames are flowing (never the black loading
    /// surface), and keeps the thumbnail while the big window is open.
    pub(super) fn update_inline(&self) {
        let show_video = self.video_available.get()
            && self.showing_frames.get()
            && !self.pip_active.get()
            && !self.video_window_open.get();
        self.thumb.set_visible(!show_video);
        // The one GL surface lives wherever it is visible: miniature in
        // the bar, or the video window overlay (also under PiP, which
        // moves the whole window content).
        // The clamp is a ScrolledWindow, so the surface's parent is its
        // internal viewport, never the clamp itself: checking equality
        // with the clamp meant the surface NEVER moved to the overlay
        // and the video window opened black (reproduced in the harness
        // 2026-12-28, in_overlay=false at miniature size). Anything not
        // in the overlay counts as miniature.
        let in_miniature = !self
            .gl_area
            .parent()
            .is_some_and(|parent| parent == self.video_overlay.clone().upcast::<gtk::Widget>());
        // The surface belongs in the overlay only while the video
        // window (or PiP) is up; otherwise it stays in the miniature,
        // realized, even while the thumbnail covers it.
        let want_overlay = self.pip_active.get() || self.video_window_open.get();
        let moved = if want_overlay && in_miniature {
            self.thumb_clamp.set_child(None::<&gtk::Widget>);
            self.video_overlay.add_overlay(&self.gl_area);
            true
        } else if !want_overlay && !in_miniature {
            self.video_overlay.remove_overlay(&self.gl_area);
            self.thumb_clamp.set_child(Some(&self.gl_area));
            true
        } else {
            false
        };
        if moved {
            self.gl_area.queue_resize();
        }
        if moved && self.stream_active.get() {
            self.reload_pos
                .set(self.mpv.get_double("time-pos").unwrap_or(0.0));
            self.reload_pending.set(true);
            self.reload_after
                .set(Some(std::time::Instant::now() + Duration::from_millis(400)));
        }
        self.gl_area.queue_render();
    }

    /// Enable/disable all transport controls (idle = nothing playing).
    fn set_controls_enabled(&self, on: bool) {
        self.btn_play.set_sensitive(on);
        self.btn_back10.set_sensitive(on);
        self.btn_fwd10.set_sensitive(on);
        self.ov_back10.set_sensitive(on);
        self.ov_fwd10.set_sensitive(on);
        self.btn_stop.set_sensitive(on);
        self.scale.set_sensitive(on);
        self.volume.set_sensitive(on);
        self.ov_play.set_sensitive(on);
        self.ov_scale.set_sensitive(on);
        self.ov_volume.set_sensitive(on);
        if on {
            // prev/next + inline video refine themselves per queue/item.
            self.update_nav();
        } else {
            self.btn_prev.set_sensitive(false);
            self.btn_next.set_sensitive(false);
            self.ov_prev.set_sensitive(false);
            self.ov_next.set_sensitive(false);
        }
    }

    /// Load the player-bar thumbnail from `url` (off-thread, recycle-safe).
    fn load_thumbnail(self: &Rc<Self>, url: &str) {
        let thumb = self.thumb.clone();
        if url.is_empty() {
            thumb.set_icon_name(Some("bigtube-audio-x-generic-symbolic"));
            return;
        }
        let gen = self.thumb_token.fetch_add(1, Ordering::SeqCst) + 1;
        let token = self.thumb_token.clone();
        let (tx, rx) = async_channel::bounded::<Option<Vec<u8>>>(1);
        let url = url.to_string();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(crate::row::fetch_bytes(&url));
        });
        glib::spawn_future_local(async move {
            let Ok(Some(bytes)) = rx.recv().await else {
                return;
            };
            if token.load(Ordering::SeqCst) != gen {
                return;
            }
            if let Some(tex) = crate::row::decode_texture_sized(&bytes, 60, 40) {
                thumb.set_paintable(Some(&tex));
            }
        });
    }

    /// Toggle play/pause from a global shortcut (Space). A no-op when nothing
    /// has been loaded, so pressing Space with an empty player does nothing.
    pub fn toggle_from_shortcut(&self) {
        if self.now_playing.url().is_empty() {
            return;
        }
        self.toggle();
    }

    fn toggle(&self) {
        if self.mpv.get_flag("pause").unwrap_or(true) {
            self.paused_by_user.set(false);
            self.mpv.set_flag("pause", false);
            self.set_play_icon("bigtube-media-playback-pause-symbolic");
        } else {
            self.paused_by_user.set(true);
            self.mpv.set_flag("pause", true);
            self.set_play_icon("bigtube-media-playback-start-symbolic");
        }
    }

    fn stop(&self) {
        // Invalidate any pending resolution and clear the queue.
        self.token.fetch_add(1, Ordering::SeqCst);
        self.stream_active.set(false);
        self.queue.replace(Vec::new());
        self.index.set(0);
        // Clear the highlight: nothing is playing anymore.
        self.now_playing.set_url("");
        self.paused_by_user.set(false);
        self.showing_frames.set(false);
        self.set_loading(false);
        self.mpv.stop();
        self.set_play_icon("bigtube-media-playback-start-symbolic");
        self.scale.set_value(0.0);
        self.ov_scale.set_value(0.0);
        self.time_cur.set_text("--:--");
        self.time_tot.set_text("--:--");
        self.ov_cur.set_text("--:--");
        self.ov_tot.set_text("--:--");
        self.title_lbl.set_text(&tr("Unknown Title"));
        self.video_window.set_title(Some(&tr("BigTube Player")));
        self.artist_lbl.set_text(&tr("Unknown Artist"));
        self.thumb
            .set_icon_name(Some("bigtube-image-x-generic-symbolic"));
        self.set_video_enabled(false);
        // Idle: disable every control until something plays again.
        self.set_controls_enabled(false);
    }

    /// Jump `delta` seconds from the current position. Short jumps land
    /// inside the already-downloaded cache, unlike a seek-bar drag to a
    /// far position.
    pub(super) fn seek_relative(self: &Rc<Self>, delta: f64) {
        let pos = self.mpv.get_double("time-pos").unwrap_or(0.0);
        let dur = self.duration.get();
        let base = self.pending_seek.get().unwrap_or(pos);
        let target = if dur > 0.0 {
            (base + delta).clamp(0.0, dur)
        } else {
            (base + delta).max(0.0)
        };
        self.pending_seek.set(Some(target));
        let gen = self.seek_gen.get().wrapping_add(1);
        self.seek_gen.set(gen);
        let player = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(350), move || {
            if player.seek_gen.get() != gen {
                return; // more clicks came in; the last one fires
            }
            player.pending_seek.set(None);
            player.do_seek(target);
        });
    }

    fn do_seek(self: &Rc<Self>, target: f64) {
        // mpv seeks the proxied stream directly: the proxy serves any
        // aligned chunk on demand, so no cache-file swap is needed.
        self.mpv.seek_absolute(target);
        tracing::debug!("seek to {target:.0}s");
    }

    fn update_position(&self) {
        if !self.stream_active.get() {
            return;
        }
        // Buffering shows the spinner instead of the play button, but
        // never while the user paused on purpose.
        let buffering = self.mpv.get_flag("paused-for-cache").unwrap_or(false);
        if buffering && !self.paused_by_user.get() {
            self.set_loading(true);
        } else if !buffering {
            self.set_loading(false);
        }
        let pos = self.mpv.get_double("time-pos").unwrap_or(0.0);
        let dur = self.mpv.get_double("duration").unwrap_or(0.0);
        self.duration.set(dur);
        if dur > 0.0 {
            let frac = (pos / dur).clamp(0.0, 1.0);
            let cur = fmt_time(pos);
            // Right label counts the remaining time down (e.g. "-12:34").
            let remaining = format!("-{}", fmt_time((dur - pos).max(0.0)));
            if self.pending_seek.get().is_none() {
                self.scale.set_value(frac);
                self.ov_scale.set_value(frac);
            }
            self.time_cur.set_text(&cur);
            self.time_tot.set_text(&remaining);
            self.ov_cur.set_text(&cur);
            self.ov_tot.set_text(&remaining);
        }
        // Real playback progress means the current track works — clear the
        // error streak so a later failure starts skipping fresh.
        if pos > 0.0 {
            self.error_streak.set(0);
        }
    }
}

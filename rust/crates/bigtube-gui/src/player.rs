//! GStreamer player (port decision: GStreamer-only, no MPV fallback).
//!
//! A GStreamer pipeline renders video into a `gtk4paintablesink`, whose
//! `paintable` is shown in a `Gtk.Picture` inside a detachable video window.
//! The bottom player bar holds the transport controls, mirroring the Python
//! `control_box`: thumbnail, title + artist, prev/play/stop/next, current time /
//! seek / total time, volume, and a video-window toggle. Stream URLs are
//! resolved via `bigtube_core::player`.
//!
//! Playback is queue-based: `play_queue` seeds a list and an index; prev/next and
//! end-of-stream walk the queue.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gst::prelude::*;
use gstreamer as gst;
use gtk::glib;
use gtk::prelude::GestureSingleExt;
use gtk::prelude::WidgetExt;

use bigtube_core::player::{extract_stream_urls, StreamError, StreamSource, StreamUrls};
use bigtube_core::preview_proxy::{proxy_googlevideo, PreviewProxy};
use serde_json::json;

use crate::i18n::tr;
use crate::objects::NowPlaying;

const PIP_MIN_WIDTH: i32 = 256;
const PIP_MIN_HEIGHT: i32 = 144;
const VIDEO_MIN_WIDTH: i32 = 480;
const VIDEO_MIN_HEIGHT: i32 = 270;

fn video_window_size(parent_width: i32, parent_height: i32) -> (i32, i32) {
    let parent_width = parent_width.max(1);
    let parent_height = parent_height.max(1);
    let max_width = (parent_width - 32).max(1);
    let max_height = (parent_height - 32).max(1);
    let min_width = VIDEO_MIN_WIDTH.min(max_width);
    let min_height = VIDEO_MIN_HEIGHT.min(max_height);
    let width = (parent_width * 3 / 4).clamp(min_width, max_width);
    let height = (parent_height * 3 / 4).clamp(min_height, max_height);
    (width, height)
}

fn pip_resize_edge(x: f64, y: f64, width: f64, height: f64) -> Option<gtk::gdk::SurfaceEdge> {
    const EDGE_SIZE: f64 = 12.0;

    let west = x <= EDGE_SIZE;
    let east = x >= width - EDGE_SIZE;
    let north = y <= EDGE_SIZE;
    let south = y >= height - EDGE_SIZE;
    match (north, south, west, east) {
        (true, _, true, _) => Some(gtk::gdk::SurfaceEdge::NorthWest),
        (true, _, _, true) => Some(gtk::gdk::SurfaceEdge::NorthEast),
        (_, true, true, _) => Some(gtk::gdk::SurfaceEdge::SouthWest),
        (_, true, _, true) => Some(gtk::gdk::SurfaceEdge::SouthEast),
        (true, _, _, _) => Some(gtk::gdk::SurfaceEdge::North),
        (_, true, _, _) => Some(gtk::gdk::SurfaceEdge::South),
        (_, _, true, _) => Some(gtk::gdk::SurfaceEdge::West),
        (_, _, _, true) => Some(gtk::gdk::SurfaceEdge::East),
        _ => None,
    }
}

fn pip_resize_cursor(edge: gtk::gdk::SurfaceEdge) -> &'static str {
    match edge {
        gtk::gdk::SurfaceEdge::NorthWest | gtk::gdk::SurfaceEdge::SouthEast => "nwse-resize",
        gtk::gdk::SurfaceEdge::NorthEast | gtk::gdk::SurfaceEdge::SouthWest => "nesw-resize",
        gtk::gdk::SurfaceEdge::North | gtk::gdk::SurfaceEdge::South => "ns-resize",
        gtk::gdk::SurfaceEdge::East | gtk::gdk::SurfaceEdge::West => "ew-resize",
        _ => "default",
    }
}

/// Update a persisted setting in memory and schedule the debounced disk write.
fn persist_setting(key: &str, value: serde_json::Value) {
    if bigtube_core::config::global()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .set_mem(key, value)
    {
        crate::app::config_saver().touch();
    }
}

/// Speaker glyph for a volume level (and mute state).
fn volume_icon(value: f64, muted: bool) -> &'static str {
    if muted || value <= 0.001 {
        "bigtube-audio-volume-muted-symbolic"
    } else if value < 0.34 {
        "bigtube-audio-volume-low-symbolic"
    } else if value < 0.67 {
        "bigtube-audio-volume-medium-symbolic"
    } else {
        "bigtube-audio-volume-high-symbolic"
    }
}

/// One volume control: a single speaker button whose icon tracks the level and
/// mute state, opening a popover that holds the mute toggle next to the slider.
/// Mute lives *inside* the popover on purpose — as its own bar button it sat
/// beside the volume button as a second, near-identical speaker icon.
/// Returns the button plus its slider and mute toggle so the caller can mirror
/// the bottom bar's control and the video overlay's.
fn volume_control() -> (gtk::MenuButton, gtk::Scale, gtk::ToggleButton) {
    let btn = gtk::MenuButton::new();
    btn.set_icon_name(volume_icon(1.0, false));
    btn.add_css_class("flat");
    btn.set_valign(gtk::Align::Center);
    btn.set_tooltip_text(Some(&tr("Volume")));
    crate::app::a11y_label(&btn, &tr("Volume"));

    let mute = gtk::ToggleButton::new();
    mute.set_icon_name("bigtube-audio-volume-muted-symbolic");
    mute.add_css_class("flat");
    mute.set_focus_on_click(false);
    mute.set_valign(gtk::Align::Center);
    mute.set_tooltip_text(Some(&tr("Mute")));
    crate::app::a11y_label(&mute, &tr("Mute"));

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.02);
    scale.set_draw_value(false);
    scale.set_width_request(150);
    scale.set_hexpand(true);
    scale.set_valign(gtk::Align::Center);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_margin_top(6);
    row.set_margin_bottom(6);
    row.set_margin_start(6);
    row.set_margin_end(6);
    row.append(&mute);
    row.append(&scale);

    let popover = gtk::Popover::new();
    popover.set_child(Some(&row));
    btn.set_popover(Some(&popover));
    (btn, scale, mute)
}

/// One entry in the playback queue.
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
enum RepeatMode {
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
    pipeline: gst::Pipeline,
    video_queue: gst::Element,
    audio_queue: gst::Element,
    sources: RefCell<Vec<gst::Element>>,
    thumb: gtk::Image,
    title_lbl: gtk::Label,
    artist_lbl: gtk::Label,
    btn_play: gtk::Button,
    btn_prev: gtk::Button,
    btn_next: gtk::Button,
    btn_back10: gtk::Button,
    btn_fwd10: gtk::Button,
    btn_stop: gtk::Button,
    spinner: gtk::DrawingArea,
    scale: gtk::ProgressBar,
    time_cur: gtk::Label,
    time_tot: gtk::Label,
    thumb_stack: gtk::Stack,
    video_available: Cell<bool>,
    // True once real video frames are flowing — until then we keep the
    // thumbnail visible instead of the black, frame-less video surface.
    showing_frames: Cell<bool>,
    volume: gtk::MenuButton,
    // Cycles Off → All → One; icon/active state reflect the current mode.
    btn_repeat: gtk::ToggleButton,
    video_window: adw::Window,
    pip_window: adw::Window,
    pip_size: Cell<(i32, i32)>,
    pip_size_timer: RefCell<Option<glib::SourceId>>,
    video_content: gtk::WindowHandle,
    video_header: adw::HeaderBar,
    parent_window: adw::ApplicationWindow,
    pip_active: Cell<bool>,
    pip_restore_visible: Cell<bool>,
    // Overlay controls inside the detachable video window (mirror of the bar).
    video_toolbar: adw::ToolbarView,
    video_overlay: gtk::Overlay,
    ov_prev: gtk::Button,
    ov_play: gtk::Button,
    ov_next: gtk::Button,
    ov_back10: gtk::Button,
    ov_fwd10: gtk::Button,
    ov_return: gtk::Button,
    ov_close: gtk::Button,
    ov_fs: gtk::Button,
    ov_scale: gtk::ProgressBar,
    ov_cur: gtk::Label,
    ov_tot: gtk::Label,
    ov_volume: gtk::MenuButton,
    ov_reveal: gtk::Revealer,
    ov_box: gtk::Box,
    // Bumped on each pointer motion; a scheduled auto-hide only fires if it
    // still matches (i.e. no motion happened in between).
    autohide_gen: Cell<u64>,
    // Briefly true right after auto-hiding: swallows the synthetic motion event
    // that blanking the cursor itself emits, so it doesn't immediately un-hide
    // (which caused the pointer to flicker).
    suppress_motion: Cell<bool>,
    // True while the overlay volume slider popup is open: the pointer is then on
    // the popup's own surface (no window motion), so the auto-hide must NOT fire
    // and pull the bar — and the slider — out from under the user.
    ov_menu_open: Cell<bool>,
    // Bumped on each seek-bar movement; only the last scheduled seek fires,
    // so dragging the thumb does not flush-seek the pipeline dozens of
    // times (measured 2026-12-18: the thumb bounced straight back, the
    // pipeline errored and the player skipped to the next track).
    duration: Rc<Cell<f64>>,
    // True once the sources were swapped to the proxy cache files;
    // seeks then go straight to the pipeline without swapping again.
    on_cache_files: Cell<bool>,
    // Accumulated seek target while clicks keep coming; only the
    // settled target fires, so rapid +-10 clicks do not restart the
    // pipeline on every click (measured 2026-12-18: repeated clicks
    // errored and skipped tracks).
    pending_seek: Cell<Option<f64>>,
    seek_gen: Cell<u64>,
    token: Arc<AtomicU64>,
    thumb_token: Arc<AtomicU64>,
    queue: RefCell<Vec<QueueItem>>,
    index: Cell<usize>,
    // True while the user has explicitly paused, so buffering doesn't auto-resume.
    paused_by_user: Cell<bool>,
    // Consecutive stream errors with no successful playback in between. Lets us
    // skip a broken track (e.g. an expired URL that errors instead of ending
    // cleanly) without looping forever when every item fails.
    error_streak: Cell<usize>,
    // True only while the current item's stream is actually started.
    // Bus EOS/Error messages queued by the PREVIOUS item (pipeline set to
    // Null, sources removed) must not advance the queue: with video+audio
    // sources that was 2-3 stale messages skipping the first tracks of a
    // Play All (reported 2026-12-27).
    stream_active: Cell<bool>,
    // Local bounded-range proxies serving the current googlevideo streams;
    // they must outlive playback, so they live here until the next item.
    preview_proxies: RefCell<Vec<PreviewProxy>>,
    // Observable "current track" handle that result rows watch to highlight the
    // row being played.
    now_playing: NowPlaying,
    // End-of-track behaviour (persisted as "player_repeat").
    repeat_mode: Cell<RepeatMode>,
    // Keeps the pipeline bus watch alive: its guard removes the watch on drop,
    // so it must outlive `build()`.
    _bus_watch: RefCell<Option<gst::bus::BusWatchGuard>>,
    on_stream_error: Rc<dyn Fn(StreamError)>,
}

/// Build the player and its bottom bar widget, or `None` when the required
/// GStreamer elements are missing. A missing video stack must NOT take down the
/// whole app (downloads/conversion still work) — every caller already treats the
/// player as optional, so we just disable playback and skip the transport bar.
pub fn build(
    parent: &adw::ApplicationWindow,
    on_stream_error: Rc<dyn Fn(StreamError)>,
) -> Option<(Rc<Player>, gtk::Widget)> {
    let pipeline = gst::Pipeline::new();
    let make_element = |factory: &str| match gst::ElementFactory::make(factory).build() {
        Ok(element) => Some(element),
        Err(error) => {
            tracing::warn!(
                "playback disabled — GStreamer element '{factory}' unavailable: {error}"
            );
            None
        }
    };
    let video_queue = make_element("queue")?;
    let video_convert = make_element("videoconvert")?;
    let sink = match gst::ElementFactory::make("gtk4paintablesink").build() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                "playback disabled — 'gtk4paintablesink' unavailable \
                 (install the GStreamer gtk4 plugin): {e}"
            );
            return None;
        }
    };
    let paintable: gtk::gdk::Paintable = sink.property("paintable");

    let audio_queue = make_element("queue")?;
    let audio_convert = make_element("audioconvert")?;
    let audio_resample = make_element("audioresample")?;
    let audio_volume = make_element("volume")?;
    let audio_sink = match gst::ElementFactory::make("pulsesink").build() {
        Ok(sink) => sink,
        Err(pulse_error) => match gst::ElementFactory::make("autoaudiosink").build() {
            Ok(sink) => sink,
            Err(auto_error) => {
                tracing::warn!(
                    "playback disabled — no audio sink available \
                     (pulsesink: {pulse_error}; autoaudiosink: {auto_error})"
                );
                return None;
            }
        },
    };
    if audio_sink.has_property("client-name") {
        audio_sink.set_property("client-name", "BigTube");
    }
    let sink_controls_volume = audio_sink.has_property("volume") && audio_sink.has_property("mute");

    if let Err(error) = pipeline.add_many([
        &video_queue,
        &video_convert,
        &sink,
        &audio_queue,
        &audio_convert,
        &audio_resample,
        &audio_volume,
        &audio_sink,
    ]) {
        tracing::warn!("playback disabled — could not build GStreamer pipeline: {error}");
        return None;
    }
    if let Err(error) = gst::Element::link_many([&video_queue, &video_convert, &sink]) {
        tracing::warn!("playback disabled — could not link video output: {error}");
        return None;
    }
    if let Err(error) = gst::Element::link_many([
        &audio_queue,
        &audio_convert,
        &audio_resample,
        &audio_volume,
        &audio_sink,
    ]) {
        tracing::warn!("playback disabled — could not link audio output: {error}");
        return None;
    }

    // Video surface in a detachable window.
    let picture = gtk::Picture::new();
    picture.set_paintable(Some(&paintable));
    picture.set_can_shrink(true);
    picture.set_content_fit(gtk::ContentFit::Contain);
    picture.set_hexpand(true);
    picture.set_vexpand(true);

    // Plain header bar (just the title + standard window controls). Fullscreen is
    // toggled from the overlay control bar over the video, not the header.
    let header = adw::HeaderBar::new();

    // Overlay controls — a compact mirror of the bottom bar that floats over the
    // video so playback stays drivable when the window is maximized or
    // fullscreen (the main window's bar is then unreachable). It auto-hides in
    // fullscreen and reappears on pointer motion.
    let ov_prev = gtk::Button::from_icon_name("bigtube-media-skip-backward-symbolic");
    let ov_play = gtk::Button::from_icon_name("bigtube-media-playback-start-symbolic");
    let ov_next = gtk::Button::from_icon_name("bigtube-media-skip-forward-symbolic");
    let ov_back10 = gtk::Button::from_icon_name("bigtube-media-seek-backward-10-symbolic");
    let ov_fwd10 = gtk::Button::from_icon_name("bigtube-media-seek-forward-10-symbolic");
    let ov_return = gtk::Button::from_icon_name("bigtube-view-restore-symbolic");
    let ov_close = gtk::Button::from_icon_name("window-close-symbolic");
    let ov_fs = gtk::Button::from_icon_name("bigtube-view-fullscreen-symbolic");
    // Flat (not circular) so the strip stays slim.
    for (b, tip) in [
        (&ov_prev, tr("Previous")),
        (&ov_play, tr("Play/Pause")),
        (&ov_next, tr("Next")),
        (&ov_back10, tr("Back 10 seconds")),
        (&ov_fwd10, tr("Forward 10 seconds")),
        (&ov_return, tr("Return to BigTube")),
        (&ov_close, tr("Close Picture-in-Picture")),
        (&ov_fs, tr("Fullscreen")),
    ] {
        b.add_css_class("flat");
        b.set_focus_on_click(false);
        b.set_valign(gtk::Align::Center);
        b.set_tooltip_text(Some(&tip));
        crate::app::a11y_label(b, &tip);
    }
    ov_return.set_visible(false);
    ov_close.set_visible(false);

    let ov_cur = gtk::Label::new(Some("--:--"));
    ov_cur.add_css_class("numeric");
    // Progress only, no thumb: far seeks through the preview proxy are
    // unreliable, so position changes go through the ±10s buttons.
    let ov_scale = gtk::ProgressBar::new();
    ov_scale.set_hexpand(true);
    ov_scale.set_valign(gtk::Align::Center);
    let ov_tot = gtk::Label::new(Some("--:--"));
    ov_tot.add_css_class("numeric");

    // Volume + mute mirror for the video window, kept in sync with the bottom
    // bar's audio volume element.
    let (ov_volume, ov_vol_scale, ov_vol_mute) = volume_control();

    // A single slim row: transport + time + seek + volume + fullscreen.
    let ov_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    ov_box.add_css_class("osd");
    ov_box.add_css_class("toolbar");
    ov_box.set_halign(gtk::Align::Fill);
    ov_box.set_hexpand(true);
    ov_box.set_margin_start(10);
    ov_box.set_margin_end(10);
    ov_box.set_margin_bottom(10);
    ov_box.set_margin_top(2);
    ov_box.append(&ov_prev);
    ov_box.append(&ov_back10);
    ov_box.append(&ov_play);
    ov_box.append(&ov_fwd10);
    ov_box.append(&ov_next);
    ov_box.append(&ov_return);
    ov_box.append(&ov_close);
    ov_box.append(&ov_cur);
    ov_box.append(&ov_scale);
    ov_box.append(&ov_tot);
    ov_box.append(&ov_volume);
    ov_box.append(&ov_fs);

    let ov_reveal = gtk::Revealer::new();
    ov_reveal.set_transition_type(gtk::RevealerTransitionType::SlideUp);
    ov_reveal.set_valign(gtk::Align::End);
    ov_reveal.set_halign(gtk::Align::Fill);
    ov_reveal.set_hexpand(true);
    ov_reveal.set_child(Some(&ov_box));
    // Start hidden; the controls appear on the first pointer motion.
    ov_reveal.set_reveal_child(false);

    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&picture));
    overlay.add_overlay(&ov_reveal);
    // Thin rule under the video (windowed/maximized); dropped in fullscreen.
    overlay.add_css_class("video-frame");

    let video_view = adw::ToolbarView::new();
    video_view.add_top_bar(&header);
    video_view.set_content(Some(&overlay));
    let drag_handle = gtk::WindowHandle::new();
    drag_handle.set_child(Some(&video_view));
    let video_window = adw::Window::builder()
        .transient_for(parent)
        .title(tr("BigTube Player"))
        .default_width(854)
        .default_height(480)
        .resizable(true)
        .hide_on_close(true)
        .content(&drag_handle)
        .build();
    crate::app::apply_theme_classes(&video_window);
    // Use a fresh native surface for PiP so its initial size is independent of
    // the video window's saved fullscreen/maximized geometry.
    let pip_window = adw::Window::builder()
        .title("Picture-in-Picture")
        .default_width(PIP_MIN_WIDTH)
        .default_height(PIP_MIN_HEIGHT)
        .resizable(true)
        .decorated(false)
        .hide_on_close(true)
        .build();
    let pip_size = bigtube_core::config::global()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get("player_pip_size")
        .as_array()
        .and_then(|size| {
            let width = i32::try_from(size.first()?.as_i64()?).ok()?;
            let height = i32::try_from(size.get(1)?.as_i64()?).ok()?;
            (width >= PIP_MIN_WIDTH && height >= PIP_MIN_HEIGHT).then_some((width, height))
        })
        .unwrap_or((PIP_MIN_WIDTH, PIP_MIN_HEIGHT));
    if let Some(app) = parent.application() {
        pip_window.set_application(Some(&app));
    }
    crate::app::apply_theme_classes(&pip_window);

    // --- Bottom bar (control_box) — floating, rounded card with a shadow. ---
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_widget_name("control_box");
    bar.add_css_class("card");
    bar.add_css_class("rounded");
    bar.set_hexpand(true);
    bar.set_halign(gtk::Align::Fill);
    bar.set_margin_top(6);
    bar.set_margin_bottom(10);
    bar.set_margin_start(10);
    bar.set_margin_end(10);

    // Thumbnail / inline video. A stack swaps between the static thumbnail
    // (audio or idle) and a small live video surface that shares the pipeline
    // paintable; clicking the area opens the detachable video window. The area
    // is a fixed 16:9 box; the video is cropped to cover it (no stretching) and
    // overflow is clipped so it never resizes/deforms the bar.
    const THUMB_W: i32 = 96;
    const THUMB_H: i32 = 54;

    let thumb = gtk::Image::from_icon_name("bigtube-image-x-generic-symbolic");
    thumb.set_pixel_size(40);
    thumb.set_size_request(THUMB_W, THUMB_H);

    let small_video = gtk::Picture::new();
    small_video.set_paintable(Some(&paintable));
    small_video.set_content_fit(gtk::ContentFit::Cover);
    small_video.set_can_shrink(true);
    small_video.set_hexpand(false);
    small_video.set_vexpand(false);
    small_video.set_size_request(THUMB_W, THUMB_H);
    // A Picture reports its natural size as the video's full resolution, and a
    // size_request only sets a *minimum* — so on its own it would grow the bar
    // to the video size. Wrapping it in a non-scrolling ScrolledWindow clamps
    // it: the viewport's natural size is its own fixed request, not the child's.
    let video_clamp = gtk::ScrolledWindow::new();
    video_clamp.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Never);
    video_clamp.set_hexpand(false);
    video_clamp.set_vexpand(false);
    video_clamp.set_size_request(THUMB_W, THUMB_H);
    video_clamp.set_child(Some(&small_video));

    let thumb_stack = gtk::Stack::new();
    thumb_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    thumb_stack.add_named(&thumb, Some("thumb"));
    thumb_stack.add_named(&video_clamp, Some("video"));
    thumb_stack.set_visible_child_name("thumb");
    thumb_stack.add_css_class("rounded");
    thumb_stack.set_halign(gtk::Align::Center);
    thumb_stack.set_valign(gtk::Align::Center);
    thumb_stack.set_hexpand(false);
    thumb_stack.set_vexpand(false);
    thumb_stack.set_margin_start(6);
    // Lock the box to 16:9 and clip the video so it can't grow the bar.
    thumb_stack.set_size_request(THUMB_W, THUMB_H);
    thumb_stack.set_overflow(gtk::Overflow::Hidden);
    thumb_stack.set_tooltip_text(Some(&tr("Toggle Video Window")));
    thumb_stack.set_cursor_from_name(Some("pointer"));
    let thumb_click = gtk::GestureClick::new();
    thumb_stack.add_controller(thumb_click.clone());

    // Title + artist.
    let title_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    title_box.set_valign(gtk::Align::Center);
    let title_lbl = gtk::Label::new(Some(&tr("Unknown Title")));
    title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title_lbl.set_width_chars(18);
    title_lbl.set_max_width_chars(20);
    title_lbl.set_xalign(0.0);
    let artist_lbl = gtk::Label::new(Some(&tr("Unknown Artist")));
    artist_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artist_lbl.set_xalign(0.0);
    artist_lbl.add_css_class("caption");
    artist_lbl.add_css_class("dim-label");
    title_box.append(&title_lbl);
    title_box.append(&artist_lbl);

    // Transport buttons.
    let btn_prev = gtk::Button::from_icon_name("bigtube-media-skip-backward-symbolic");
    btn_prev.add_css_class("flat");
    btn_prev.set_focus_on_click(false);
    btn_prev.set_tooltip_text(Some(&tr("Previous")));
    crate::app::a11y_label(&btn_prev, &tr("Previous"));
    btn_prev.set_sensitive(false);
    let btn_play = gtk::Button::from_icon_name("bigtube-media-playback-start-symbolic");
    btn_play.add_css_class("circular");
    btn_play.set_focus_on_click(false);
    btn_play.set_tooltip_text(Some(&tr("Play/Pause")));
    crate::app::a11y_label(&btn_play, &tr("Play/Pause"));
    let btn_stop = gtk::Button::from_icon_name("bigtube-media-playback-stop-symbolic");
    btn_stop.add_css_class("flat");
    btn_stop.set_focus_on_click(false);
    btn_stop.set_tooltip_text(Some(&tr("Stop")));
    crate::app::a11y_label(&btn_stop, &tr("Stop"));
    let btn_back10 = gtk::Button::from_icon_name("bigtube-media-seek-backward-10-symbolic");
    btn_back10.add_css_class("flat");
    btn_back10.set_focus_on_click(false);
    btn_back10.set_tooltip_text(Some(&tr("Back 10 seconds")));
    crate::app::a11y_label(&btn_back10, &tr("Back 10 seconds"));
    let btn_fwd10 = gtk::Button::from_icon_name("bigtube-media-seek-forward-10-symbolic");
    btn_fwd10.add_css_class("flat");
    btn_fwd10.set_focus_on_click(false);
    btn_fwd10.set_tooltip_text(Some(&tr("Forward 10 seconds")));
    crate::app::a11y_label(&btn_fwd10, &tr("Forward 10 seconds"));
    let btn_next = gtk::Button::from_icon_name("bigtube-media-skip-forward-symbolic");
    btn_next.add_css_class("flat");
    btn_next.set_focus_on_click(false);
    btn_next.set_tooltip_text(Some(&tr("Next")));
    crate::app::a11y_label(&btn_next, &tr("Next"));
    btn_next.set_sensitive(false);
    // Buffering spinner shown in place of the play button while loading.
    let spinner = crate::app::widgets::make_spinner(16, [0; 4], false);
    spinner.set_visible(false);
    let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    button_box.set_halign(gtk::Align::Center);
    // Symmetric transport: stop sits outside the prev/-10/play/+10/next
    // group so it does not break the mirror around play.
    button_box.append(&btn_stop);
    button_box.append(&btn_prev);
    button_box.append(&btn_back10);
    button_box.append(&btn_play);
    button_box.append(&spinner);
    button_box.append(&btn_fwd10);
    button_box.append(&btn_next);

    // Seek bar with time labels.
    let time_cur = gtk::Label::new(Some("--:--"));
    time_cur.add_css_class("numeric");
    let scale = gtk::ProgressBar::new();
    scale.set_hexpand(true);
    scale.set_valign(gtk::Align::Center);
    let time_tot = gtk::Label::new(Some("--:--"));
    time_tot.add_css_class("numeric");
    let progress_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    progress_box.append(&time_cur);
    progress_box.append(&scale);
    progress_box.append(&time_tot);

    // The center column groups the buttons over the seek bar, vertically
    // centered so the controls aren't glued to the top edge of the bar.
    let player_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    player_box.set_hexpand(true);
    player_box.set_valign(gtk::Align::Center);
    player_box.set_margin_top(6);
    player_box.set_margin_bottom(4);
    player_box.append(&button_box);
    player_box.append(&progress_box);

    // Volume + mute for the bottom bar (one speaker button; the slider and the
    // mute toggle live in its popover).
    let (volume, vol_scale, vol_mute) = volume_control();
    // Restore the persisted volume (and mirror it into the pipeline/overlay —
    // the sync handlers below aren't connected yet at this point).
    let saved_volume = bigtube_core::config::global()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get("player_volume")
        .as_f64()
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    vol_scale.set_value(saved_volume);
    ov_vol_scale.set_value(saved_volume);
    audio_volume.set_property(
        "volume",
        if sink_controls_volume {
            1.0
        } else {
            saved_volume
        },
    );
    if sink_controls_volume {
        audio_sink.set_property("volume", saved_volume);
    }

    // Repeat mode: Off → All → One (persisted; applied after the Player exists).
    let btn_repeat = gtk::ToggleButton::new();
    btn_repeat.set_icon_name("bigtube-media-playlist-repeat-symbolic");
    btn_repeat.add_css_class("flat");
    btn_repeat.set_focus_on_click(false);
    btn_repeat.set_valign(gtk::Align::Center);
    btn_repeat.set_tooltip_text(Some(&tr("Repeat: off")));
    crate::app::a11y_label(&btn_repeat, &tr("Repeat: off"));

    // Opens the favorites modal (view/play/remove/clear the starred list).
    let btn_favorites = gtk::Button::from_icon_name("bigtube-emblem-favorite-symbolic");
    btn_favorites.add_css_class("flat");
    btn_favorites.set_focus_on_click(false);
    // Center vertically so it doesn't stretch to the bar's full height (which
    // makes its hover/highlight a tall block instead of a compact button).
    btn_favorites.set_valign(gtk::Align::Center);
    // A little breathing room on its right so the heart isn't flush against the
    // bar's edge (it's the last control in the bar).
    btn_favorites.set_margin_end(6);
    btn_favorites.set_tooltip_text(Some(&tr("Favorites")));
    crate::app::a11y_label(&btn_favorites, &tr("Favorites"));

    bar.append(&thumb_stack);
    bar.append(&title_box);
    bar.append(&player_box);
    bar.append(&btn_repeat);
    bar.append(&volume);
    bar.append(&btn_favorites);

    let player = Rc::new(Player {
        pipeline: pipeline.clone(),
        video_queue: video_queue.clone(),
        audio_queue: audio_queue.clone(),
        sources: RefCell::new(Vec::new()),
        thumb: thumb.clone(),
        title_lbl,
        artist_lbl,
        btn_play: btn_play.clone(),
        btn_prev: btn_prev.clone(),
        btn_next: btn_next.clone(),
        btn_back10: btn_back10.clone(),
        btn_fwd10: btn_fwd10.clone(),
        btn_stop: btn_stop.clone(),
        spinner: spinner.clone(),
        scale: scale.clone(),
        time_cur,
        time_tot,
        thumb_stack: thumb_stack.clone(),
        video_available: Cell::new(false),
        showing_frames: Cell::new(false),
        volume: volume.clone(),
        btn_repeat: btn_repeat.clone(),
        video_window: video_window.clone(),
        pip_window: pip_window.clone(),
        pip_size: Cell::new(pip_size),
        pip_size_timer: RefCell::new(None),
        video_content: drag_handle.clone(),
        video_header: header.clone(),
        parent_window: parent.clone(),
        pip_active: Cell::new(false),
        pip_restore_visible: Cell::new(false),
        video_toolbar: video_view.clone(),
        video_overlay: overlay.clone(),
        ov_prev: ov_prev.clone(),
        ov_play: ov_play.clone(),
        ov_next: ov_next.clone(),
        ov_back10: ov_back10.clone(),
        ov_fwd10: ov_fwd10.clone(),
        ov_return: ov_return.clone(),
        ov_close: ov_close.clone(),
        ov_fs: ov_fs.clone(),
        ov_scale: ov_scale.clone(),
        ov_cur,
        ov_tot,
        ov_volume: ov_volume.clone(),
        ov_reveal: ov_reveal.clone(),
        ov_box: ov_box.clone(),
        autohide_gen: Cell::new(0),
        suppress_motion: Cell::new(false),
        ov_menu_open: Cell::new(false),
        duration: Rc::new(Cell::new(0.0)),
        on_cache_files: Cell::new(false),
        pending_seek: Cell::new(None),
        seek_gen: Cell::new(0),
        token: Arc::new(AtomicU64::new(0)),
        thumb_token: Arc::new(AtomicU64::new(0)),
        queue: RefCell::new(Vec::new()),
        index: Cell::new(0),
        paused_by_user: Cell::new(false),
        error_streak: Cell::new(0),
        stream_active: Cell::new(false),
        preview_proxies: RefCell::new(Vec::new()),
        now_playing: NowPlaying::new(),
        repeat_mode: Cell::new(RepeatMode::Off),
        _bus_watch: RefCell::new(None),
        on_stream_error,
    });

    {
        let p = player.clone();
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(move |_, x, y| {
            if !p.pip_active.get() || p.suppress_motion.get() {
                return;
            }
            let cursor = pip_resize_edge(
                x,
                y,
                f64::from(p.video_overlay.width()),
                f64::from(p.video_overlay.height()),
            )
            .map(pip_resize_cursor);
            p.video_overlay.set_cursor_from_name(cursor);
        });
        let p_leave = player.clone();
        motion.connect_leave(move |_| {
            if p_leave.pip_active.get() && !p_leave.suppress_motion.get() {
                p_leave.video_overlay.set_cursor(None);
            }
        });
        player.video_overlay.add_controller(motion);
    }
    {
        let p = player.clone();
        let resize = gtk::GestureDrag::builder().button(1).build();
        resize.connect_drag_begin(move |gesture, x, y| {
            if !p.pip_active.get() {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            let Some(edge) = pip_resize_edge(
                x,
                y,
                f64::from(p.video_overlay.width()),
                f64::from(p.video_overlay.height()),
            ) else {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            };
            let Some(device) = gesture.current_event_device() else {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            };
            let resize_window = if p.pip_active.get() {
                &p.pip_window
            } else {
                &p.video_window
            };
            let Some(toplevel) = resize_window
                .surface()
                .and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok())
            else {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            };
            gesture.set_state(gtk::EventSequenceState::Claimed);
            toplevel.begin_resize(edge, Some(&device), 1, x, y, gesture.current_event_time());
        });
        player.video_overlay.add_controller(resize);
    }

    // Restore the persisted repeat mode and cycle it on click (Off → All → One).
    {
        let saved = bigtube_core::config::global()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get_string("player_repeat");
        player.set_repeat_mode(RepeatMode::from_config(&saved), false);
        let p = player.clone();
        btn_repeat.connect_clicked(move |_| {
            let next = match p.repeat_mode.get() {
                RepeatMode::Off => RepeatMode::All,
                RepeatMode::All => RepeatMode::One,
                RepeatMode::One => RepeatMode::Off,
            };
            p.set_repeat_mode(next, true);
        });
    }

    // Open the favorites popover (anchored to this button).
    {
        let p = player.clone();
        btn_favorites.connect_clicked(move |b| {
            crate::app::favorites::open_popover(b, &p);
        });
    }
    // Fill the player-bar heart whenever there are any favorites at all (an
    // at-a-glance "you have favorites to open"); outline when the list is empty.
    // Refreshes whenever the favorites list changes anywhere.
    {
        let btn = btn_favorites.clone();
        let refresh = Rc::new(move || {
            let any = !crate::app::favorites::favorites().list().is_empty();
            btn.set_icon_name(if any {
                "bigtube-emblem-favorite-filled-symbolic"
            } else {
                "bigtube-emblem-favorite-symbolic"
            });
        });
        {
            let r = refresh.clone();
            crate::app::favorites::watch().connect_rev_notify(move |_| r());
        }
        refresh();
    }
    // Play / pause.
    {
        let p = player.clone();
        btn_play.connect_clicked(move |_| p.toggle());
    }
    // Let result rows drive play/pause through the shared NowPlaying handle.
    {
        let p = player.clone();
        player
            .now_playing
            .set_toggle_cb(Rc::new(move || p.toggle()));
    }
    // Stop.
    {
        let p = player.clone();
        btn_stop.connect_clicked(move |_| p.stop());
    }
    // Previous / next.
    {
        let p = player.clone();
        btn_prev.connect_clicked(move |_| p.prev());
    }
    {
        let p = player.clone();
        btn_next.connect_clicked(move |_| p.next());
    }
    // Back / forward 10 seconds.
    {
        let p = player.clone();
        btn_back10.connect_clicked(move |_| p.seek_relative(-10.0));
    }
    {
        let p = player.clone();
        btn_fwd10.connect_clicked(move |_| p.seek_relative(10.0));
    }
    {
        let p = player.clone();
        ov_back10.connect_clicked(move |_| p.seek_relative(-10.0));
    }
    {
        let p = player.clone();
        ov_fwd10.connect_clicked(move |_| p.seek_relative(10.0));
    }
    // Volume + mute → audio output, mirrored between the bottom bar and the
    // video-window overlay. A shared guard stops the mirrored `set_value` /
    // `set_active` calls from ping-ponging back through the handlers.
    {
        let syncing = Rc::new(Cell::new(false));
        let scales = [vol_scale.clone(), ov_vol_scale.clone()];
        let mutes = [vol_mute.clone(), ov_vol_mute.clone()];
        let buttons = [volume.clone(), ov_volume.clone()];

        // Push one (volume, muted) state onto the audio output and every mirror.
        let apply: Rc<dyn Fn(f64, bool)> = {
            let audio_volume = audio_volume.clone();
            let audio_sink = audio_sink.clone();
            let syncing = syncing.clone();
            let scales = scales.clone();
            let mutes = mutes.clone();
            let buttons = buttons.clone();
            Rc::new(move |value: f64, muted: bool| {
                if sink_controls_volume {
                    audio_sink.set_property("volume", value);
                    audio_sink.set_property("mute", muted);
                } else {
                    audio_volume.set_property("volume", value);
                    audio_volume.set_property("mute", muted);
                }
                if syncing.replace(true) {
                    return; // already mirroring this change
                }
                for s in &scales {
                    if (s.value() - value).abs() > f64::EPSILON {
                        s.set_value(value);
                    }
                }
                let tip = if muted { tr("Unmute") } else { tr("Mute") };
                for m in &mutes {
                    m.set_active(muted);
                    m.set_tooltip_text(Some(&tip));
                    crate::app::a11y_label(m, &tip);
                }
                // The bar/overlay button shows the level at a glance, so the
                // popover doesn't have to be open to see it.
                for b in &buttons {
                    b.set_icon_name(volume_icon(value, muted));
                }
                syncing.set(false);
            })
        };

        for s in &scales {
            let apply = apply.clone();
            let mute = mutes[0].clone();
            s.connect_value_changed(move |sc| {
                let v = sc.value();
                persist_setting("player_volume", json!(v));
                apply(v, mute.is_active());
            });
        }
        for m in &mutes {
            let apply = apply.clone();
            let scale = scales[0].clone();
            m.connect_toggled(move |mb| apply(scale.value(), mb.is_active()));
        }
        // Normalize icons/tooltips for the restored volume.
        apply(saved_volume, false);
    }
    // Click the thumbnail/inline-video area to pop out the big video window.
    {
        let p = player.clone();
        thumb_click.connect_released(move |_, _, _, _| {
            if p.video_available.get() {
                if p.pip_active.get() {
                    p.restore_from_picture_in_picture();
                } else {
                    p.present_video_window();
                }
            }
        });
    }
    // Keyboard shortcuts on the big video window: Space toggles play/pause,
    // F11 toggles fullscreen, Escape exits fullscreen then closes (the X /
    // title-bar close already works via hide_on_close).
    {
        let w = video_window.clone();
        let p = player.clone();
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(move |_, keyval, _, _| match keyval {
            gtk::gdk::Key::space => {
                p.toggle();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::F11 => {
                if w.is_fullscreen() {
                    w.unfullscreen();
                } else {
                    w.fullscreen();
                }
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Escape => {
                if w.is_fullscreen() {
                    w.unfullscreen();
                } else {
                    w.set_visible(false);
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        video_window.add_controller(key);
    }
    // Swap the miniature from thumbnail to live video only once real frames are
    // flowing, so it never shows a black surface while loading/buffering.
    {
        let p = player.clone();
        paintable.connect_invalidate_contents(move |_| {
            if !p.showing_frames.get() {
                p.showing_frames.set(true);
                p.update_inline();
            }
        });
    }
    // While the big window is open, show the static thumbnail in the bar; when
    // it closes, return to the inline video.
    {
        let stack = thumb_stack.clone();
        let reveal = ov_reveal.clone();
        let p = player.clone();
        video_window.connect_show(move |_| {
            stack.set_visible_child_name("thumb");
            // The control bar starts hidden each time the window opens; it shows
            // again on the first pointer motion.
            reveal.set_reveal_child(false);
            // PiP keeps the fullscreen action hidden.
            p.ov_fs.set_visible(!p.pip_active.get());
        });
    }
    {
        let p = player.clone();
        video_window.connect_hide(move |w| {
            if p.pip_active.get() {
                p.update_inline();
                return;
            }
            p.ov_fs.set_visible(true);
            // Don't reopen stuck in fullscreen next time.
            if w.is_fullscreen() {
                w.unfullscreen();
            }
            w.set_cursor(None); // restore pointer in case it was blanked
            p.video_overlay.set_cursor(None);
            p.update_inline();
        });
    }
    {
        let p = player.clone();
        pip_window.connect_show(move |_| p.show_controls());
    }
    {
        let p = player.clone();
        pip_window.connect_hide(move |_| {
            if p.pip_active.get() {
                p.leave_picture_in_picture(false);
            }
        });
    }
    // Overlay transport buttons drive the same player.
    {
        let p = player.clone();
        ov_play.connect_clicked(move |_| p.toggle());
    }
    {
        let p = player.clone();
        ov_prev.connect_clicked(move |_| p.prev());
    }
    {
        let p = player.clone();
        ov_next.connect_clicked(move |_| p.next());
    }
    {
        let p = player.clone();
        ov_return.connect_clicked(move |_| {
            p.restore_from_picture_in_picture();
            p.parent_window.present();
        });
    }
    {
        let p = player.clone();
        ov_close.connect_clicked(move |_| {
            if p.pip_active.get() {
                p.pip_window.set_visible(false);
            } else {
                p.video_window.set_visible(false);
            }
        });
    }
    // Fullscreen toggle (overlay control bar over the video).
    {
        let w = video_window.clone();
        ov_fs.connect_clicked(move |_| {
            if w.is_fullscreen() {
                w.unfullscreen();
            } else {
                w.fullscreen();
            }
        });
    }
    // Keep the toggle icons in sync with the actual window state.
    {
        let p = player.clone();
        video_window.connect_maximized_notify(move |_| {
            // Maximizing starts the auto-hide cycle; restoring pins controls +
            // pointer back on.
            p.show_controls();
        });
    }
    {
        let p = player.clone();
        let of = ov_fs.clone();
        video_window.connect_fullscreened_notify(move |w| {
            let icon = if w.is_fullscreen() {
                "bigtube-view-restore-symbolic"
            } else {
                "bigtube-view-fullscreen-symbolic"
            };
            of.set_icon_name(icon);
            // The bottom rule only makes sense windowed/maximized.
            if w.is_fullscreen() {
                p.video_overlay.remove_css_class("video-frame");
            } else {
                p.video_overlay.add_css_class("video-frame");
            }
            // Entering fullscreen starts the auto-hide cycle; leaving it pins the
            // controls + header back on.
            p.show_controls();
        });
    }
    // Reveal the overlay controls (and header) + pointer on real pointer motion;
    // they auto-hide again after a couple idle seconds.
    //
    // The controller is on the WINDOW, not the overlay: revealing/hiding the top
    // bar shifts the overlay's content, which — for a controller on the overlay —
    // would change the (stationary) pointer's widget-relative coordinates and
    // read as phantom motion, un-hiding everything in a loop. Window-relative
    // coordinates are stable across those internal reveals. A small delta guard
    // plus the post-blank suppression flag drop the remaining synthetic events.
    add_controls_motion_controller(&video_window, &player);
    add_controls_motion_controller(&pip_window, &player);
    add_pip_drag_controller(&video_window, &player);
    add_pip_drag_controller(&pip_window, &player);

    // Pin the overlay bar while the volume/mute popover is open; restart the
    // auto-hide cycle when it closes (see `ov_menu_open`).
    if let Some(popup) = player.ov_volume.popover() {
        let p_open = player.clone();
        popup.connect_map(move |_| p_open.ov_menu_open.set(true));
        let p_close = player.clone();
        popup.connect_unmap(move |_| {
            p_close.ov_menu_open.set(false);
            p_close.show_controls();
        });
    }

    // Bus watch: handle buffering (HLS/network streams), advance on EOS, stop on
    // error.
    if let Some(bus) = pipeline.bus() {
        let p = player.clone();
        let watch = bus.add_watch_local(move |_, msg| {
            match msg.view() {
                // Network/adaptive (HLS) streams pause to fill the buffer and
                // post BUFFERING messages — we MUST pause until 100%, then
                // resume, or playback stalls and nothing ever shows.
                gst::MessageView::Buffering(b) => {
                    let percent = b.percent();
                    if percent < 100 {
                        let _ = p.pipeline.set_state(gst::State::Paused);
                        p.set_loading(true);
                    } else {
                        p.set_loading(false);
                        // Only resume if something is still meant to be playing.
                        // A BUFFERING(100) queued just before stop() (or before
                        // the next track's URI is set) would otherwise flip the
                        // pipeline back to Playing and resurrect the old stream.
                        if !p.paused_by_user.get() && !p.now_playing.url().is_empty() {
                            let _ = p.pipeline.set_state(gst::State::Playing);
                        }
                    }
                }
                gst::MessageView::Eos(_) => {
                    if !p.stream_active.replace(false) {
                        return glib::ControlFlow::Continue;
                    }
                    let advanced = p.advance_after_eos();
                    if !advanced {
                        p.stop();
                    }
                }
                gst::MessageView::Error(err) => {
                    // An error from a source that is no longer in the
                    // pipeline belongs to the previous track: its proxy
                    // was dropped on the switch, its souphttpsrc dies
                    // with "streaming stopped, reason error (-5)", and
                    // advancing here skips the NEW track (log
                    // 2026-12-27, uridecodebin numbers climbing by 2).
                    if !is_current_source(&p, err.src()) {
                        return glib::ControlFlow::Continue;
                    }
                    if !p.stream_active.replace(false) {
                        return glib::ControlFlow::Continue;
                    }
                    let error = err.error().to_string();
                    // Debug + source name the element that failed; the
                    // plain error alone ("Internal data stream error")
                    // cannot tell a proxy truncation from a decoder
                    // failure (one unexplained skip, 2026-12-27).
                    let dbg_info = err.debug().unwrap_or_default();
                    let source = err
                        .src()
                        .map(|src| src.name().to_string())
                        .unwrap_or_default();
                    tracing::error!(
                        "GStreamer error: {error} (source: {source}, debug: {dbg_info})"
                    );
                    // No bot-block dialog from a mid-playback pipeline
                    // error: a dropped connection also surfaces here as
                    // Forbidden/502 from the proxy, and blaming YouTube
                    // for a network failure misleads (reported
                    // 2026-12-27). Explicit blocks are reported by the
                    // extraction path, which sees yt-dlp's own wording.
                    p.handle_stream_error();
                }
                _ => {}
            }
            glib::ControlFlow::Continue
        });
        // Hold the guard for the player's lifetime; dropping it removes the watch.
        if let Ok(guard) = watch {
            player._bus_watch.replace(Some(guard));
        }
    }

    // Position/duration update loop.
    {
        let p = player.clone();
        glib::timeout_add_local(Duration::from_millis(500), move || {
            p.update_position();
            glib::ControlFlow::Continue
        });
    }

    // Start idle: nothing playing, all controls disabled.
    player.set_controls_enabled(false);

    Some((player, bar.upcast()))
}

impl Player {
    fn present_video_window(&self) {
        let size = video_window_size(self.parent_window.width(), self.parent_window.height());
        self.video_window.set_default_size(size.0, size.1);
        self.video_window.present();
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
    fn show_controls(self: &Rc<Self>) {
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
            // The title bar only auto-hides in fullscreen.
            if this.video_window.is_fullscreen() {
                this.video_toolbar.set_reveal_top_bars(false);
            }
            // Suppress motion BEFORE blanking the cursor to avoid synthetic events
            // from immediately un-hiding the controls in a loop.
            this.suppress_motion.set(true);
            let blank = gtk::gdk::Cursor::from_name("none", None);
            this.video_overlay.set_cursor(blank.as_ref());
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

    fn play_index(self: &Rc<Self>, i: usize) {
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

        // Bump the generation; drop any in-flight resolution.
        let gen = self.token.fetch_add(1, Ordering::SeqCst) + 1;
        self.stream_active.set(false);

        // Stop the previous stream NOW so it doesn't keep playing (audio/video)
        // while we resolve/buffer the new one — the switch must be clean.
        let _ = self.pipeline.set_state(gst::State::Null);
        // Drop the previous item's proxies NOW, not at start_stream:
        // their downloaders would keep fetching (and retrying) against
        // googlevideo while the new item resolves, and parallel streams
        // from one IP get refused with 403.
        self.preview_proxies.borrow_mut().clear();
        // Forget the old sources too, so their late errors are
        // recognized as stale instead of advancing the new queue.
        // They must leave the pipeline as well: clearing only the
        // list left dead decodebins linked to the queues and even
        // local files stopped playing (reported 2026-12-27).
        for source in self.sources.borrow_mut().drain(..) {
            let _ = self.pipeline.remove(&source);
        }

        // Reset the time/seek display so it doesn't show the previous video's
        // position until the new one's position updates.
        self.duration.set(0.0);
        self.scale.set_fraction(0.0);
        self.time_cur.set_text(&fmt_time(0.0));
        self.time_tot.set_text("--:--");
        self.ov_scale.set_fraction(0.0);
        self.ov_cur.set_text(&fmt_time(0.0));
        self.ov_tot.set_text("--:--");

        if item.is_local {
            let shown_artist = if item.artist.is_empty() {
                tr("Unknown Artist")
            } else {
                item.artist.clone()
            };
            self.artist_lbl.set_text(&shown_artist);
            self.start_stream(StreamUrls {
                video: StreamSource {
                    url: item.url.clone(),
                    headers: Vec::new(),
                },
                audio: None,
            });
            return;
        }

        self.resolve_preview(item, gen);
    }

    /// Resolve `item`'s preview stream and start playback.
    fn resolve_preview(self: &Rc<Self>, item: QueueItem, gen: u64) {
        self.artist_lbl.set_text(&tr("Buffering..."));
        self.set_loading(true);
        let (tx, rx) = async_channel::bounded::<Option<Result<StreamUrls, StreamError>>>(1);
        let url_thread = item.url.clone();
        let token = self.token.clone();
        std::thread::spawn(move || {
            // Rapid clicks: only the last one extracts. Spawning a
            // yt-dlp per click piles up extractions that compete for
            // the network and freeze the preview on the first frame
            // (reported 2026-12-27).
            std::thread::sleep(Duration::from_millis(300));
            if token.load(Ordering::SeqCst) != gen {
                let _ = tx.send_blocking(None);
                return;
            }
            let _ = tx.send_blocking(Some(extract_stream_urls(&url_thread)));
        });

        let this = self.clone();
        let artist = item.artist.clone();
        glib::spawn_future_local(async move {
            let Ok(Some(result)) = rx.recv().await else {
                return;
            };
            if this.token.load(Ordering::SeqCst) != gen {
                return; // superseded
            }
            this.set_loading(false);
            let resolved = match result {
                Ok(resolved) => resolved,
                Err(error) => {
                    this.stop();
                    (this.on_stream_error)(error);
                    return;
                }
            };
            this.start_stream(resolved);
            let shown_artist = if artist.is_empty() {
                tr("Unknown Artist")
            } else {
                artist
            };
            this.artist_lbl.set_text(&shown_artist);
        });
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

    /// Configure one muxed or two separate sources, then start playback.
    /// googlevideo sources are served through the local bounded-range
    /// proxy, since the CDN refuses the open-ended requests GStreamer makes.
    fn start_stream(&self, streams: StreamUrls) {
        self.paused_by_user.set(false);
        let _ = self.pipeline.set_state(gst::State::Null);
        for source in self.sources.borrow_mut().drain(..) {
            let _ = self.pipeline.remove(&source);
        }
        self.preview_proxies.borrow_mut().clear();
        self.on_cache_files.set(false);
        self.pending_seek.set(None);

        let video_uri = self.proxied_uri(&streams.video);
        let (video_uri, video_headers, audio_source) = match streams.audio {
            Some(audio) => (video_uri, streams.video.headers, Some(audio)),
            None => (video_uri, streams.video.headers, None),
        };
        let sources = match audio_source {
            Some(audio) => {
                let video_source =
                    match self.add_uri_source(&video_uri, &video_headers, true, false) {
                        Ok(source) => source,
                        Err(error) => {
                            tracing::warn!("could not add preview video stream: {error}");
                            self.set_loading(false);
                            return;
                        }
                    };
                let audio_uri = self.proxied_uri(&audio);
                match self.add_uri_source(&audio_uri, &audio.headers, false, true) {
                    Ok(audio_source) => vec![video_source, audio_source],
                    Err(error) => {
                        tracing::warn!("could not add preview audio stream: {error}");
                        let _ = self.pipeline.remove(&video_source);
                        self.set_loading(false);
                        return;
                    }
                }
            }
            None => match self.add_uri_source(&video_uri, &video_headers, true, true) {
                Ok(source) => vec![source],
                Err(error) => {
                    tracing::warn!("could not add media stream: {error}");
                    self.set_loading(false);
                    return;
                }
            },
        };
        self.sources.replace(sources);
        // Drop EOS/Error messages still queued from the previous item so
        // they cannot skip this track before it even starts.
        if let Some(bus) = self.pipeline.bus() {
            bus.set_flushing(true);
            bus.set_flushing(false);
        }
        if let Err(error) = self.pipeline.set_state(gst::State::Playing) {
            tracing::warn!("could not start media pipeline: {error}");
            let _ = self.pipeline.set_state(gst::State::Null);
            for source in self.sources.borrow_mut().drain(..) {
                let _ = self.pipeline.remove(&source);
            }
            self.set_loading(false);
            return;
        }
        self.stream_active.set(true);
        self.set_play_icon("bigtube-media-playback-pause-symbolic");
    }

    /// The URI GStreamer should open for `source`: the local proxy for
    /// googlevideo streams, the direct URL otherwise.
    fn proxied_uri(&self, source: &StreamSource) -> String {
        match proxy_googlevideo(source) {
            Some(proxy) => {
                let uri = proxy.local_url().to_string();
                self.preview_proxies.borrow_mut().push(proxy);
                uri
            }
            None => stream_uri(source),
        }
    }

    fn add_uri_source(
        &self,
        uri: &str,
        headers: &[(String, String)],
        accepts_video: bool,
        accepts_audio: bool,
    ) -> Result<gst::Element, glib::BoolError> {
        let source = gst::ElementFactory::make("uridecodebin").build()?;
        source.set_property("uri", uri);
        let headers = headers.to_vec();
        source.connect("source-setup", false, move |values| {
            if let Ok(http_source) = values[1].get::<gst::Element>() {
                configure_http_source(&http_source, &headers);
            }
            None
        });

        let video_sink_pad = self
            .video_queue
            .static_pad("sink")
            .expect("video queue sink");
        let audio_sink_pad = self
            .audio_queue
            .static_pad("sink")
            .expect("audio queue sink");
        source.connect_pad_added(move |_, source_pad| {
            let caps = source_pad
                .current_caps()
                .unwrap_or_else(|| source_pad.query_caps(None));
            let Some(media_type) = caps.structure(0).map(|structure| structure.name()) else {
                return;
            };
            let sink_pad = if accepts_video && media_type.starts_with("video/") {
                &video_sink_pad
            } else if accepts_audio && media_type.starts_with("audio/") {
                &audio_sink_pad
            } else {
                return;
            };
            if !sink_pad.is_linked() {
                if let Err(error) = source_pad.link(sink_pad) {
                    tracing::warn!("could not link decoded {media_type} stream: {error}");
                }
            }
        });
        self.pipeline.add(&source)?;
        Ok(source)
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
    fn update_inline(&self) {
        let show_video = self.video_available.get()
            && self.showing_frames.get()
            && !self.pip_active.get()
            && !self.video_window.is_visible();
        self.thumb_stack
            .set_visible_child_name(if show_video { "video" } else { "thumb" });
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
        let (_, state, _) = self.pipeline.state(Some(gst::ClockTime::ZERO));
        if state == gst::State::Playing {
            self.paused_by_user.set(true);
            let _ = self.pipeline.set_state(gst::State::Paused);
            self.set_play_icon("bigtube-media-playback-start-symbolic");
        } else {
            self.paused_by_user.set(false);
            let _ = self.pipeline.set_state(gst::State::Playing);
            self.set_play_icon("bigtube-media-playback-pause-symbolic");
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
        self.preview_proxies.borrow_mut().clear();
        self.paused_by_user.set(false);
        self.showing_frames.set(false);
        self.set_loading(false);
        let _ = self.pipeline.set_state(gst::State::Null);
        self.set_play_icon("bigtube-media-playback-start-symbolic");
        self.scale.set_fraction(0.0);
        self.ov_scale.set_fraction(0.0);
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
    fn seek_relative(self: &Rc<Self>, delta: f64) {
        let pos = self
            .pipeline
            .query_position::<gst::ClockTime>()
            .map(|t| t.seconds() as f64)
            .unwrap_or(0.0);
        let dur = self.duration.get();
        let base = self.pending_seek.get().unwrap_or(pos);
        let target = (base + delta).clamp(0.0, if dur > 0.0 { dur } else { base + delta });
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
        match self.pipeline.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
            gst::ClockTime::from_seconds(target as u64),
        ) {
            Ok(()) => tracing::debug!("seek to {target:.0}s ok"),
            Err(error) if !self.on_cache_files.get() => {
                tracing::info!("seek refused ({error}); swapping to cache files");
                self.swap_to_cache_files(target);
            }
            Err(error) => tracing::warn!("seek to {target:.0}s failed: {error}"),
        }
    }

    /// GStreamer refuses to seek the fragmented MP4 YouTube serves over
    /// HTTP, but the same bytes as local files seek fine (measured
    /// 2026-12-18). Replace the HTTP sources with the proxies' cache
    /// files — the downloaders keep filling them — then seek once the
    /// new sources preroll. The proxies stay alive in `preview_proxies`.
    fn swap_to_cache_files(self: &Rc<Self>, target: f64) {
        let uris: Vec<String> = self
            .preview_proxies
            .borrow()
            .iter()
            .map(|proxy| {
                // No HTTP client reads after the swap, so tell the
                // downloader to fetch the whole stream into the file.
                proxy.download_all();
                format!("file://{}", proxy.cache_path().display())
            })
            .collect();
        if uris.is_empty() {
            return;
        }
        let _ = self.pipeline.set_state(gst::State::Null);
        for source in self.sources.borrow_mut().drain(..) {
            let _ = self.pipeline.remove(&source);
        }
        let mut sources = Vec::new();
        for (index, uri) in uris.iter().enumerate() {
            // Two proxies: video first, then audio. One: muxed.
            let (accepts_video, accepts_audio) = if uris.len() == 1 {
                (true, true)
            } else if index == 0 {
                (true, false)
            } else {
                (false, true)
            };
            match self.add_uri_source(uri, &[], accepts_video, accepts_audio) {
                Ok(source) => sources.push(source),
                Err(error) => {
                    tracing::warn!("could not add cache file source: {error}");
                    return;
                }
            }
        }
        self.sources.replace(sources);
        self.on_cache_files.set(true);
        if let Some(bus) = self.pipeline.bus() {
            bus.set_flushing(true);
            bus.set_flushing(false);
        }
        self.stream_active.set(true);
        if let Err(error) = self.pipeline.set_state(gst::State::Playing) {
            tracing::warn!("could not restart pipeline on cache files: {error}");
            return;
        }
        // Seek once prerolled; retry briefly while the demuxers settle.
        let player = self.clone();
        let mut attempts = 0;
        glib::timeout_add_local(Duration::from_millis(300), move || {
            attempts += 1;
            match player.pipeline.seek_simple(
                gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                gst::ClockTime::from_seconds(target as u64),
            ) {
                Ok(()) => {
                    tracing::info!("seek to {target:.0}s on cache files ok");
                    glib::ControlFlow::Break
                }
                Err(error) if attempts < 10 => {
                    tracing::debug!("cache seek attempt {attempts} refused: {error}");
                    glib::ControlFlow::Continue
                }
                Err(error) => {
                    tracing::warn!("seek to {target:.0}s on cache files failed: {error}");
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn update_position(&self) {
        // Nothing playing → skip the position/duration queries. current_state()
        // is a cheap cached read (no blocking pipeline query), so the 500ms tick
        // costs almost nothing while idle.
        let st = self.pipeline.current_state();
        if st != gst::State::Playing && st != gst::State::Paused {
            return;
        }
        let pos = self
            .pipeline
            .query_position::<gst::ClockTime>()
            .map(|t| t.seconds() as f64)
            .unwrap_or(0.0);
        let dur = self
            .pipeline
            .query_duration::<gst::ClockTime>()
            .map(|t| t.seconds() as f64)
            .unwrap_or(0.0);
        self.duration.set(dur);
        if dur > 0.0 {
            let frac = pos / dur;
            let cur = fmt_time(pos);
            // Right label counts the remaining time down (e.g. "-12:34").
            let remaining = format!("-{}", fmt_time((dur - pos).max(0.0)));
            self.scale.set_fraction(frac);
            self.time_cur.set_text(&cur);
            self.time_tot.set_text(&remaining);
            self.ov_scale.set_fraction(frac);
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

fn add_controls_motion_controller<W: IsA<gtk::Widget>>(window: &W, player: &Rc<Player>) {
    let player = player.clone();
    let last = Rc::new(Cell::new((f64::NAN, f64::NAN)));
    let motion = gtk::EventControllerMotion::new();
    motion.connect_motion(move |_, x, y| {
        if player.suppress_motion.get() {
            return;
        }
        let (last_x, last_y) = last.get();
        if (x - last_x).abs() < 1.0 && (y - last_y).abs() < 1.0 {
            return;
        }
        last.set((x, y));
        player.show_controls();
    });
    window.add_controller(motion);
}

fn add_pip_drag_controller<W: IsA<gtk::Window>>(window: &W, player: &Rc<Player>) {
    let target = window.clone().upcast::<gtk::Window>();
    let drag = gtk::GestureClick::new();
    drag.set_button(1);
    let player = player.clone();
    let target_for_callback = target.clone();
    drag.connect_pressed(move |gesture, _, x, y| {
        if !player.pip_active.get() || target_for_callback.is_fullscreen() {
            return;
        }
        if let Some(hit) = target_for_callback.pick(x, y, gtk::PickFlags::DEFAULT) {
            if hit.is_ancestor(&player.ov_reveal) {
                return;
            }
        }
        let Some(surface) = target_for_callback.surface() else {
            return;
        };
        let Some(toplevel) = surface.downcast_ref::<gtk::gdk::Toplevel>() else {
            return;
        };
        let Some(device) = gesture.current_event_device() else {
            return;
        };
        toplevel.begin_move(
            &device,
            gesture.current_button() as i32,
            x,
            y,
            gesture.current_event_time(),
        );
    });
    target.add_controller(drag);
}

fn to_uri(url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://") {
        url.to_string()
    } else {
        glib::filename_to_uri(url, None)
            .map(|s| s.to_string())
            .unwrap_or_else(|_| url.to_string())
    }
}

fn stream_uri(source: &StreamSource) -> String {
    to_uri(&source.url)
}

/// Whether a bus message source sits inside one of the player's
/// current uridecodebin sources. Walks parents: the failing element
/// is usually the souphttpsrc nested inside the decodebin.
fn is_current_source(player: &Player, src: Option<&gst::Object>) -> bool {
    let Some(src) = src else { return true };
    let current: Vec<String> = player
        .sources
        .borrow()
        .iter()
        .map(|source| source.name().to_string())
        .collect();
    if current.is_empty() {
        // No current source: any error is from a removed one, and the
        // queue may already hold the next playlist (log 2026-12-27,
        // uridecodebin0 skipping the first track of a fresh session).
        return false;
    }
    let mut node = Some(src.clone());
    while let Some(object) = node {
        if current
            .iter()
            .any(|name| name == &object.name().to_string())
        {
            return true;
        }
        node = object.parent();
    }
    false
}

fn configure_http_source(source: &gst::Element, headers: &[(String, String)]) {
    let mut extra_headers = gst::Structure::new_empty("headers");
    let mut has_extra_headers = false;
    let mut user_agent = None;

    for (name, value) in headers {
        if name.eq_ignore_ascii_case("user-agent") {
            user_agent = Some(value);
        } else {
            extra_headers.set(name, value);
            has_extra_headers = true;
        }
    }

    if let Some(user_agent) = user_agent {
        if source.find_property("user-agent").is_some() {
            source.set_property("user-agent", user_agent);
        } else {
            extra_headers.set("User-Agent", user_agent);
            has_extra_headers = true;
        }
    }

    if has_extra_headers {
        if source.find_property("extra-headers").is_some() {
            source.set_property("extra-headers", extra_headers);
        } else {
            tracing::warn!("HTTP source does not support yt-dlp request headers");
        }
    }
}

/// Whether a local path looks like a video file (vs audio-only).
fn is_video_ext(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();
    !matches!(
        ext.as_str(),
        "mp3" | "m4a" | "wav" | "flac" | "ogg" | "opus" | "aac" | "wma"
    )
}

fn fmt_time(secs: f64) -> String {
    let s = secs as u64;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_window_uses_three_quarters_for_normal_parent_sizes() {
        assert_eq!(video_window_size(1200, 800), (900, 600));
    }

    #[test]
    fn video_window_stays_within_small_parent_bounds() {
        let (width, height) = video_window_size(400, 280);
        assert!(width <= 400);
        assert!(height <= 280);
        assert!(width > 0 && height > 0);
    }

    #[test]
    fn gstreamer_uri_keeps_the_direct_yt_dlp_stream_url() {
        let source = StreamSource {
            url: "https://media.example/direct-stream".into(),
            headers: Vec::new(),
        };
        assert_eq!(stream_uri(&source), source.url);
    }

    #[test]
    fn gstreamer_http_source_uses_yt_dlp_user_agent_property() {
        gst::init().unwrap();
        let source = gst::ElementFactory::make("souphttpsrc").build().unwrap();
        configure_http_source(
            &source,
            &[
                ("User-Agent".into(), "yt-dlp test agent".into()),
                ("Referer".into(), "https://www.youtube.com/".into()),
            ],
        );

        assert_eq!(source.property::<String>("user-agent"), "yt-dlp test agent");
        let headers = source.property::<gst::Structure>("extra-headers");
        assert_eq!(
            headers.get::<String>("Referer").unwrap(),
            "https://www.youtube.com/"
        );
    }
}

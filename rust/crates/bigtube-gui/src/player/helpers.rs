//! Small player helpers: window sizing, PiP edges, volume widget,
//! URI/time formatting and pointer controllers.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::Player;
use crate::i18n::tr;

pub(super) const PIP_MIN_WIDTH: i32 = 256;
pub(super) const PIP_MIN_HEIGHT: i32 = 144;
pub(super) const VIDEO_MIN_WIDTH: i32 = 480;
pub(super) const VIDEO_MIN_HEIGHT: i32 = 270;

pub(super) fn video_window_size(parent_width: i32, parent_height: i32) -> (i32, i32) {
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

pub(super) fn pip_resize_edge(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Option<gtk::gdk::SurfaceEdge> {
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

pub(super) fn pip_resize_cursor(edge: gtk::gdk::SurfaceEdge) -> &'static str {
    match edge {
        gtk::gdk::SurfaceEdge::NorthWest | gtk::gdk::SurfaceEdge::SouthEast => "nwse-resize",
        gtk::gdk::SurfaceEdge::NorthEast | gtk::gdk::SurfaceEdge::SouthWest => "nesw-resize",
        gtk::gdk::SurfaceEdge::North | gtk::gdk::SurfaceEdge::South => "ns-resize",
        gtk::gdk::SurfaceEdge::East | gtk::gdk::SurfaceEdge::West => "ew-resize",
        _ => "default",
    }
}

/// Update a persisted setting in memory and schedule the debounced disk write.
pub(super) fn persist_setting(key: &str, value: serde_json::Value) {
    if bigtube_core::config::global()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .set_mem(key, value)
    {
        crate::app::config_saver().touch();
    }
}

/// Speaker glyph for a volume level (and mute state).
pub(super) fn volume_icon(value: f64, muted: bool) -> &'static str {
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
pub(super) fn volume_control() -> (gtk::MenuButton, gtk::Scale, gtk::ToggleButton) {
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

pub(super) fn add_controls_motion_controller<W: IsA<gtk::Widget>>(window: &W, player: &Rc<Player>) {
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

pub(super) fn add_pip_drag_controller<W: IsA<gtk::Window>>(window: &W, player: &Rc<Player>) {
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

pub(super) fn to_uri(url: &str) -> String {
    // Local paths stay plain paths: with the ytdl hook on, mpv hands
    // file:// URIs to yt-dlp, which refuses them (harness 2026-12-28).
    url.strip_prefix("file://").unwrap_or(url).to_string()
}

/// YouTube Music watch URLs become plain YouTube watch URLs: same
/// video id, and the ytdl hook resolves the www form reliably.
pub(super) fn normalize_music_url(url: &str) -> String {
    if let Some(rest) = url
        .strip_prefix("https://music.youtube.com/watch?")
        .or_else(|| url.strip_prefix("http://music.youtube.com/watch?"))
    {
        for pair in rest.split('&') {
            if let Some(id) = pair.strip_prefix("v=") {
                if !id.is_empty() {
                    return format!("https://www.youtube.com/watch?v={id}");
                }
            }
        }
    }
    url.to_string()
}

/// Whether a local path looks like a video file (vs audio-only).
pub(super) fn is_video_ext(path: &str) -> bool {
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

pub(super) fn fmt_time(secs: f64) -> String {
    let s = secs as u64;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

/// mpv render update callback: runs on an mpv thread, so it only
/// schedules a redraw on the main loop. `ctx` is the leaked GLArea
/// reference installed in `build`.
pub(super) extern "C" fn mpv_frame_ready(ctx: *mut std::ffi::c_void) {
    if ctx.is_null() {
        return;
    }
    // Carry the leaked reference as an address: the idle closure must be
    // Send, a raw pointer is not, and the widget itself is main-thread.
    let addr = ctx as usize;
    glib::idle_add_once(move || {
        let area = unsafe { &*(addr as *const gtk::GLArea) };
        area.queue_render();
    });
}

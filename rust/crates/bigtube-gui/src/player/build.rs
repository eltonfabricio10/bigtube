//! Building the player: mpv handle, GL surface, bottom bar and the
//! detachable video/PiP windows, wired to the Player state.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use gtk::prelude::WidgetExt;

use bigtube_core::player::StreamError;
use serde_json::json;

#[cfg(debug_assertions)]
#[cfg(debug_assertions)]
use super::harness::maybe_run_self_test;
use super::helpers::{
    add_controls_motion_controller, add_pip_drag_controller, persist_setting, pip_resize_cursor,
    pip_resize_edge, volume_control, PIP_MIN_HEIGHT, PIP_MIN_WIDTH, VOLUME_ICONS,
};
use super::surface::VideoSurface;
use super::{Player, RepeatMode};
use crate::i18n::tr;
use crate::mpv::Mpv;
use crate::objects::NowPlaying;

pub fn build(
    parent: &adw::ApplicationWindow,
    on_stream_error: Rc<dyn Fn(StreamError)>,
) -> Option<(Rc<Player>, gtk::Widget)> {
    let ytdl_path = bigtube_core::config::global()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get_yt_dlp_path()
        .ok();
    let preview_cache =
        ytdl_path
            .as_deref()
            .and_then(|path| match crate::preview_cache::PreviewCache::new(path) {
                Ok(cache) => Some(cache),
                Err(error) => {
                    tracing::warn!("preview cache unavailable: {error}");
                    None
                }
            });
    let hook_path = preview_cache.as_ref().map(|cache| cache.wrapper());
    let mpv = match Mpv::new(
        hook_path
            .as_deref()
            .and_then(|p| p.to_str())
            .or(ytdl_path.as_deref()),
    ) {
        Ok(mpv) => Rc::new(mpv),
        Err(error) => {
            tracing::warn!("playback disabled — libmpv unavailable: {error}");
            return None;
        }
    };
    // A system installation can start faster than the bundled executable.
    // Check versions off the GTK thread and only switch for an exact match.
    if let Some(managed) = ytdl_path.clone() {
        let system = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("yt-dlp"))
                .find(|path| path.is_file())
        });
        if let Some(system) = system.filter(|path| path != std::path::Path::new(&managed)) {
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let version =
                    bigtube_core::updater::get_local_version(std::path::Path::new(&managed));
                let system_version = bigtube_core::updater::get_local_version(&system);
                let matching = version.as_deref().is_some_and(|v| {
                    !v.is_empty()
                        && v != "Unknown"
                        && v != "Error"
                        && Some(v) == system_version.as_deref()
                });
                let _ = tx.send_blocking(matching.then_some(system));
            });
            let player_mpv = mpv.clone();
            let cache = preview_cache.clone();
            glib::spawn_future_local(async move {
                if let Ok(Some(path)) = rx.recv().await {
                    if let Some(cache) = cache {
                        if let Err(error) = cache.set_executable(&path) {
                            tracing::warn!("could not update preview resolver: {error}");
                        }
                    } else {
                        player_mpv.set_preview_ytdl_path(&path.to_string_lossy());
                    }
                }
            });
        }
    }
    // Fixed surface: mpv renders into a texture both pictures share
    // (see surface.rs). The GLArea never moves; it only owns the GL
    // context, covered in the miniature.
    let gl_area = gtk::GLArea::new();
    gl_area.set_hexpand(true);
    gl_area.set_vexpand(true);
    gl_area.set_auto_render(false);
    gl_area.set_has_depth_buffer(false);
    gl_area.set_has_stencil_buffer(false);
    let surface = VideoSurface::new(gl_area.clone());
    surface.attach(&mpv);

    // Video surface in a detachable window (shared texture picture).

    // Plain header bar (just the title + standard window controls). Fullscreen is
    // toggled from the overlay control bar over the video, not the header.
    let header = adw::HeaderBar::new();
    header.add_css_class("flat");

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
    // Seek bar: mpv seeks the proxied stream directly, so the thumb is
    // back (the GStreamer pipeline could not seek it at all).
    let ov_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.001);
    ov_scale.set_draw_value(false);
    ov_scale.set_hexpand(true);
    ov_scale.set_valign(gtk::Align::Center);
    let ov_tot = gtk::Label::new(Some("--:--"));
    ov_tot.add_css_class("numeric");

    // Volume + mute mirror for the video window, kept in sync with the bottom
    // bar's audio volume element.
    let (ov_volume, ov_vol_mute) = volume_control();
    let ov_volume_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    ov_volume_group.append(&ov_volume);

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
    ov_box.append(&ov_volume_group);
    ov_box.append(&ov_fs);

    let ov_reveal = gtk::Revealer::new();
    ov_reveal.set_transition_type(gtk::RevealerTransitionType::SlideUp);
    ov_reveal.set_valign(gtk::Align::End);
    ov_reveal.set_halign(gtk::Align::Fill);
    ov_reveal.set_hexpand(true);
    ov_reveal.set_child(Some(&ov_box));
    ov_reveal.set_reveal_child(true);

    // big-multimedia arrangement: black bg box is the overlay's main
    // child, the GLArea rides as an overlay child.
    let video_bg = gtk::Box::new(gtk::Orientation::Vertical, 0);
    video_bg.set_hexpand(true);
    video_bg.set_vexpand(true);
    video_bg.add_css_class("background");
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&video_bg));
    overlay.add_overlay(&surface.window_widget());
    overlay.add_overlay(&ov_reveal);
    // Thin rule under the video (windowed/maximized); dropped in fullscreen.
    overlay.add_css_class("video-frame");

    let video_view = adw::ToolbarView::new();
    // Title bar embedded over the video, no division (product decision
    // 2026-12-28, like big-multimedia): content extends under a flat header.
    video_view.set_extend_content_to_top_edge(true);
    video_view.set_top_bar_style(adw::ToolbarStyle::Flat);
    video_view.add_top_bar(&header);
    video_view.set_content(Some(&overlay));
    let video_window = adw::Window::builder()
        .transient_for(parent)
        .title(tr("BigTube Player"))
        .default_width(854)
        .default_height(480)
        .resizable(true)
        .hide_on_close(true)
        .content(&video_view)
        .build();
    crate::app::apply_theme_classes(&video_window);

    let pip_window = adw::Window::builder()
        .transient_for(parent)
        .title("Picture-in-Picture")
        .default_width(PIP_MIN_WIDTH)
        .default_height(PIP_MIN_HEIGHT)
        .resizable(true)
        .decorated(false)
        .hide_on_close(true)
        .build();
    pip_window.add_css_class("pip-window");
    crate::app::apply_theme_classes(&pip_window);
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

    // The GLArea moves in here while the video window is closed; the
    // non-scrolling ScrolledWindow clamps it to the miniature box so the
    // surface's natural size cannot grow the bar.
    let video_clamp = gtk::ScrolledWindow::new();
    video_clamp.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Never);
    video_clamp.set_hexpand(false);
    video_clamp.set_vexpand(false);
    video_clamp.set_size_request(THUMB_W, THUMB_H);
    // The GL surface starts life in the miniature: the bar is mapped at
    // startup, so it realizes and mpv gets its render context before
    // the first load (a hidden window never realizes it).
    video_clamp.set_child(Some(&gl_area));

    // Overlay, not a Stack: a stack hides the GLArea while the thumb
    // shows, unrealizing it and freeing mpv's render context; the next
    // load then raced the recreate and errored (harness 2026-12-28).
    // The thumb covers the always-realized surface until frames flow.
    // Opaque theme cover: the picture icon alone is transparent and
    // the idle GL surface behind it showed as a black rectangle at
    // startup (2026-12-28). Not the `card` class: card_bg_color is
    // translucent in dark themes, so the black surface bled through
    // and the miniature still started black; `.thumb-cover` paints
    // the opaque window background (see style.css).
    let thumb_cover = gtk::Box::new(gtk::Orientation::Vertical, 0);
    thumb_cover.add_css_class("thumb-cover");
    thumb_cover.set_halign(gtk::Align::Fill);
    thumb_cover.set_valign(gtk::Align::Fill);
    thumb.set_halign(gtk::Align::Center);
    thumb.set_valign(gtk::Align::Center);
    thumb.set_hexpand(true);
    thumb.set_vexpand(true);
    thumb_cover.append(&thumb);
    let thumb_stack = gtk::Overlay::new();
    thumb_stack.set_child(Some(&video_clamp));
    thumb_stack.add_overlay(surface.mini_picture());
    thumb_stack.add_overlay(&thumb_cover);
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
    thumb_cover.set_cursor_from_name(Some("pointer"));
    gl_area.set_cursor_from_name(Some("pointer"));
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
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.001);
    scale.set_draw_value(false);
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
    let (volume, vol_mute) = volume_control();
    let volume_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    volume_group.append(&volume);
    // Restore the persisted volume (and mirror it into the pipeline/overlay —
    // the sync handlers below aren't connected yet at this point).
    let saved_volume = bigtube_core::config::global()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get("player_volume")
        .as_f64()
        .unwrap_or(1.0)
        .clamp(0.0, 1.5);
    let saved_volume = (saved_volume * 10.0).round() / 10.0;
    volume.set_value(saved_volume);
    ov_volume.set_value(saved_volume);
    mpv.set_property("volume", &format!("{}", saved_volume * 100.0));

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
    bar.append(&volume_group);
    bar.append(&btn_favorites);

    let player = Rc::new(Player {
        mpv: mpv.clone(),
        preview_cache,
        surface: surface.clone(),
        thumb: thumb.clone(),
        thumb_cover: thumb_cover.clone(),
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
        pip_size_timer: RefCell::new(None),
        pip_size: Cell::new(pip_size),
        video_content: video_view.clone(),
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
        pending_seek: Cell::new(None),
        seek_gen: Cell::new(0),
        token: Arc::new(AtomicU64::new(0)),
        thumb_token: Arc::new(AtomicU64::new(0)),
        queue: RefCell::new(Vec::new()),
        index: Cell::new(0),
        paused_by_user: Cell::new(false),
        error_streak: Cell::new(0),
        stream_active: Cell::new(false),
        video_window_open: Cell::new(false),
        load_gen: Cell::new(0),
        load_started: Cell::new(None),
        selection_started: Cell::new(None),
        playback_started: Cell::new(false),
        playback_started_at: Cell::new(None),
        video_frame_timeout_reported: Cell::new(false),
        empty_stream_retry: Cell::new(false),
        next_refresh_attempted: Cell::new(false),
        file_loaded: Cell::new(false),
        now_playing: NowPlaying::new(),
        repeat_mode: Cell::new(RepeatMode::Off),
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
        let scales = [volume.clone(), ov_volume.clone()];
        let mutes = [vol_mute.clone(), ov_vol_mute.clone()];
        let buttons = [volume.clone(), ov_volume.clone()];

        // Push one (volume, muted) state onto the audio output and every mirror.
        let apply: Rc<dyn Fn(f64, bool)> = {
            let mpv = mpv.clone();
            let syncing = syncing.clone();
            let scales = scales.clone();
            let mutes = mutes.clone();
            let buttons = buttons.clone();
            Rc::new(move |value: f64, muted: bool| {
                if syncing.replace(true) {
                    return; // already mirroring this change
                }
                mpv.set_property("volume", &format!("{}", value * 100.0));
                mpv.set_flag("mute", muted);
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
                    b.set_icons(if muted {
                        &["audio-volume-muted-symbolic"]
                    } else {
                        VOLUME_ICONS
                    });
                    b.set_tooltip_text(Some(&format!("{}: {:.0}%", tr("Volume"), value * 100.0)));
                }
                syncing.set(false);
            })
        };

        for s in &scales {
            let apply = apply.clone();
            let mute = mutes[0].clone();
            let syncing = syncing.clone();
            s.connect_value_changed(move |_, v| {
                if syncing.get() {
                    return;
                }
                let v = (v * 10.0).round().clamp(0.0, 15.0) / 10.0;
                persist_setting("player_volume", json!(v));
                apply(v, mute.is_active());
            });
        }
        for m in &mutes {
            let apply = apply.clone();
            let scale = scales[0].clone();
            m.connect_toggled(move |mb| apply(scale.value(), mb.is_active()));
        }
        for (button, mute) in buttons.iter().zip(mutes.iter()) {
            let click = gtk::GestureClick::new();
            click.set_button(3);
            let mute = mute.clone();
            click.connect_pressed(move |_, _, _, _| mute.set_active(!mute.is_active()));
            button.add_controller(click);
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
    // While the big window is open, show the static thumbnail in the bar; when
    // it closes, return to the inline video.
    {
        let reveal = ov_reveal.clone();
        let p = player.clone();
        video_window.connect_show(move |_| {
            p.video_window_open.set(true);
            p.update_inline();
            // Controls start visible; autohide after idle.
            reveal.set_reveal_child(true);
            // PiP keeps the fullscreen action hidden.
            p.ov_fs.set_visible(!p.pip_active.get());
        });
    }
    {
        let p = player.clone();
        video_window.connect_hide(move |w| {
            p.video_window_open.set(false);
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
            p.leave_picture_in_picture(false);
            p.parent_window.unminimize();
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
    add_pip_drag_controller(&pip_window, &player);

    // Pin the overlay bar while the volume/mute popover is open; restart the
    // auto-hide cycle when it closes (see `ov_menu_open`).
    {
        let popup = player.ov_volume.popup();
        let p_open = player.clone();
        popup.connect_map(move |_| p_open.ov_menu_open.set(true));
        let p_close = player.clone();
        popup.connect_unmap(move |_| {
            p_close.ov_menu_open.set(false);
            p_close.show_controls();
        });
    }

    // mpv events, drained on a short tick: end-of-file advances the
    // queue, errors skip like the old bus watch did. Polling keeps every
    // mpv call on the main thread; 50ms is far below human notice.
    {
        let p = player.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            p.drain_mpv_events();
            glib::ControlFlow::Continue
        });
    }
    // Seek bars: dragging schedules one seek once the thumb settles.
    for seek_scale in [&scale, &ov_scale] {
        let p = player.clone();
        seek_scale.connect_change_value(move |_, _, value| {
            p.request_seek_fraction(value);
            glib::Propagation::Proceed
        });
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
    #[cfg(debug_assertions)]
    #[cfg(debug_assertions)]
    maybe_run_self_test(&player);

    Some((player, bar.upcast()))
}

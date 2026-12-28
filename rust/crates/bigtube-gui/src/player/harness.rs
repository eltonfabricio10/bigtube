//! Automatic player harness (debug builds only).

#[cfg(debug_assertions)]
use std::cell::RefCell;
#[cfg(debug_assertions)]
use std::rc::Rc;
#[cfg(debug_assertions)]
use std::time::Duration;

#[cfg(debug_assertions)]
use adw::prelude::*;
#[cfg(debug_assertions)]
use gtk::glib;

#[cfg(test)]
use super::helpers::video_window_size_for_aspect;
#[cfg(debug_assertions)]
use super::Player;
#[cfg(debug_assertions)]
use super::{normalize_music_url, QueueItem};

#[cfg(debug_assertions)]
pub(super) fn maybe_run_self_test(player: &Rc<Player>) {
    let Ok(dir) = std::env::var("BIGTUBE_PLAYER_TEST_DIR") else {
        return;
    };
    let http = std::env::var("BIGTUBE_PLAYER_TEST_HTTP").unwrap_or_default();
    let player = player.clone();
    glib::timeout_add_local_once(Duration::from_millis(800), move || {
        run_self_test(player, dir, http);
    });
}

/// Snapshot the GL surface and look for a non-black pixel: proves a
/// real frame is on screen, not just that playback position advances.
#[cfg(debug_assertions)]
fn surface_has_color() -> bool {
    surface_red_pixels() > 20_000
}

#[cfg(debug_assertions)]
fn surface_red_pixels() -> usize {
    // Widget snapshot cannot read back a GtkGLArea (miniature proved
    // red on screen while snapshot said black), so capture the X
    // screen and look for the red test frame.
    let dir = std::env::var("BIGTUBE_PLAYER_TEST_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = std::path::Path::new(&dir).join("harness-shot.png");
    if std::process::Command::new("scrot")
        .arg("-o")
        .arg(&path)
        .status()
        .map(|st| !st.success())
        .unwrap_or(true)
    {
        return 0;
    }
    let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(&path) else {
        return 0;
    };
    let pixels = pixbuf.read_pixel_bytes();
    let channels = pixbuf.n_channels().max(3) as usize;
    let rowstride = pixbuf.rowstride().max(0) as usize;
    let width = pixbuf.width().max(0) as usize;
    // A windowful of red, not just the 96x54 miniature. Rowstride may
    // pad each row, so walk rows instead of the flat buffer.
    pixels
        .chunks_exact(rowstride.max(1))
        .flat_map(|row| row[..width * channels].chunks_exact(channels))
        .filter(|px| px[0] > 150 && px[1] < 80 && px[2] < 80)
        .count()
}

/// Mean luminance of the idle miniature's corners on screen. The
/// cover must be opaque theme background, never the black idle
/// surface showing through a translucent card (2026-12-28: the
/// class-only check passed in Xvfb light while dark stayed black).
#[cfg(debug_assertions)]
fn idle_thumb_metrics(player: &Player, dir: &str, file: &str) -> (f64, usize) {
    let path = std::path::Path::new(dir).join(file);
    if std::process::Command::new("scrot")
        .arg("-o")
        .arg(&path)
        .status()
        .map(|st| !st.success())
        .unwrap_or(true)
    {
        return (0.0, 0);
    }
    let Some(root) = player.thumb_cover.root() else {
        return (0.0, 0);
    };
    let Some(bounds) = player.thumb_cover.compute_bounds(&root) else {
        return (0.0, 0);
    };
    let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(&path) else {
        return (0.0, 0);
    };
    let pixels = pixbuf.read_pixel_bytes();
    let channels = pixbuf.n_channels().max(3) as usize;
    let rowstride = pixbuf.rowstride().max(0) as usize;
    let (x, y) = (bounds.x() as i32, bounds.y() as i32);
    let (w, h) = (bounds.width() as i32, bounds.height() as i32);
    // Inset past the rounded corners, clear of the centered icon.
    let points = [
        (x + 16, y + 12),
        (x + w - 17, y + 12),
        (x + 16, y + h - 13),
        (x + w - 17, y + h - 13),
    ];
    let mut sum = 0.0;
    for (px, py) in points {
        if px < 0 || py < 0 || px >= pixbuf.width() || py >= pixbuf.height() {
            return (0.0, 0);
        }
        let i = py as usize * rowstride + px as usize * channels;
        sum += (pixels[i] as f64 + pixels[i + 1] as f64 + pixels[i + 2] as f64) / 3.0;
    }
    let mean = sum / points.len() as f64;
    // Icon contrast: center pixels far from the cover background.
    // A theme-colored icon on a same-color cover counts near zero.
    let mut icon_pixels = 0usize;
    for py in (y + h / 2 - 20)..(y + h / 2 + 20) {
        for px in (x + w / 2 - 20)..(x + w / 2 + 20) {
            let i = py as usize * rowstride + px as usize * channels;
            let lum = (pixels[i] as f64 + pixels[i + 1] as f64 + pixels[i + 2] as f64) / 3.0;
            let blue_lead = pixels[i + 2] as i32 - pixels[i] as i32;
            if (lum - mean).abs() > 40.0 || blue_lead > 40 {
                icon_pixels += 1;
            }
        }
    }
    eprintln!("idle-thumb {file} bounds={x},{y} {w}x{h} luminance={mean:.1} icon={icon_pixels}");
    (mean, icon_pixels)
}

/// Orientation of the asymmetric test frame (red top, blue bottom)
/// inside a widget's on-screen bounds: (top_is_red, bottom_is_blue).
/// A solid color cannot prove orientation — the miniature shipped
/// upside down on 2026-12-28 behind a green solid-red scenario.
#[cfg(debug_assertions)]
fn orientation_in_bounds(player: &Player, dir: &str, file: &str) -> (bool, bool) {
    let path = std::path::Path::new(dir).join(file);
    if std::process::Command::new("scrot")
        .arg("-o")
        .arg(&path)
        .status()
        .map(|st| !st.success())
        .unwrap_or(true)
    {
        return (false, false);
    }
    let Some(root) = player.thumb_stack.root() else {
        return (false, false);
    };
    let Some(bounds) = player.thumb_stack.compute_bounds(&root) else {
        return (false, false);
    };
    let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(&path) else {
        return (false, false);
    };
    let pixels = pixbuf.read_pixel_bytes();
    let channels = pixbuf.n_channels().max(3) as usize;
    let rowstride = pixbuf.rowstride().max(0) as usize;
    let (x, y) = (bounds.x() as i32, bounds.y() as i32);
    let (w, h) = (bounds.width() as i32, bounds.height() as i32);
    let sample = |py: i32| -> (i32, i32) {
        let px = x + w / 2;
        if px < 0 || py < 0 || px >= pixbuf.width() || py >= pixbuf.height() {
            return (0, 0);
        }
        let i = py as usize * rowstride + px as usize * channels;
        (pixels[i] as i32, pixels[i + 2] as i32)
    };
    let (top_r, top_b) = sample(y + h / 4);
    let (bot_r, bot_b) = sample(y + 3 * h / 4);
    eprintln!(
        "orientation {file} bounds={x},{y} {w}x{h} top=({top_r},{top_b}) bottom=({bot_r},{bot_b})"
    );
    (top_r > 150 && top_b < 80, bot_b > 150 && bot_r < 80)
}

/// Whole-screen red/blue centroids for the video window: red above
/// blue means upright, whichever window holds the frame.
#[cfg(debug_assertions)]
fn orientation_on_screen(dir: &str, file: &str) -> bool {
    let path = std::path::Path::new(dir).join(file);
    if std::process::Command::new("scrot")
        .arg("-o")
        .arg(&path)
        .status()
        .map(|st| !st.success())
        .unwrap_or(true)
    {
        return false;
    }
    let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(&path) else {
        return false;
    };
    let pixels = pixbuf.read_pixel_bytes();
    let channels = pixbuf.n_channels().max(3) as usize;
    let rowstride = pixbuf.rowstride().max(0) as usize;
    let width = pixbuf.width().max(0) as usize;
    let (mut red_y, mut red_n, mut blue_y, mut blue_n) = (0u64, 0u64, 0u64, 0u64);
    for (row, line) in pixels.chunks_exact(rowstride.max(1)).enumerate() {
        for px in line[..width * channels].chunks_exact(channels) {
            if px[0] > 150 && px[1] < 80 && px[2] < 80 {
                red_y += row as u64;
                red_n += 1;
            } else if px[2] > 150 && px[0] < 80 && px[1] < 80 {
                blue_y += row as u64;
                blue_n += 1;
            }
        }
    }
    eprintln!("orientation {file} red={red_n} blue={blue_n}");
    red_n > 20_000 && blue_n > 20_000 && red_y / red_n.max(1) < blue_y / blue_n.max(1)
}

#[cfg(debug_assertions)]
fn run_self_test(player: Rc<Player>, dir: String, http: String) {
    // The black miniature was a dark-theme report; reproduce that
    // opening, not the Xvfb light default.
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    #[derive(Clone)]
    struct Step {
        name: &'static str,
        timeout_secs: u64,
    }
    let steps = vec![
        Step {
            name: "idle-thumb-cover",
            timeout_secs: 5,
        },
        Step {
            name: "idle-thumb-light",
            timeout_secs: 5,
        },
        Step {
            name: "first-playback-web",
            timeout_secs: 20,
        },
        Step {
            name: "local-file-plays",
            timeout_secs: 15,
        },
        Step {
            name: "seek-bar",
            timeout_secs: 10,
        },
        Step {
            name: "seek-minus-10",
            timeout_secs: 10,
        },
        Step {
            name: "pause-resume",
            timeout_secs: 10,
        },
        Step {
            name: "http-stream-separate-audio",
            timeout_secs: 20,
        },
        Step {
            name: "http-seek",
            timeout_secs: 15,
        },
        Step {
            name: "rapid-clicks-last-wins",
            timeout_secs: 20,
        },
        Step {
            name: "playlist-switch",
            timeout_secs: 20,
        },
        Step {
            name: "flaky-server",
            timeout_secs: 40,
        },
        Step {
            name: "orientation-miniature",
            timeout_secs: 15,
        },
        Step {
            name: "orientation-window",
            timeout_secs: 15,
        },
        Step {
            name: "video-window-frame",
            timeout_secs: 15,
        },
        Step {
            name: "switch-no-reload",
            timeout_secs: 10,
        },
        Step {
            name: "video-window-close-reopen",
            timeout_secs: 15,
        },
        Step {
            name: "audio-output-props",
            timeout_secs: 10,
        },
        Step {
            name: "ytdl-options",
            timeout_secs: 10,
        },
        Step {
            name: "music-url-normalized",
            timeout_secs: 10,
        },
        Step {
            name: "controls-autohide",
            timeout_secs: 10,
        },
        Step {
            name: "pip-window",
            timeout_secs: 15,
        },
        Step {
            name: "controls-visible-on-open",
            timeout_secs: 10,
        },
        Step {
            name: "fullscreen-toggle",
            timeout_secs: 10,
        },
    ];
    let state = Rc::new(RefCell::new((0usize, 0u64, Vec::<String>::new(), 0.0f64)));
    let tick_player = player.clone();
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let mut st = state.borrow_mut();
        let (idx, waited_ms, results, mark) = &mut *st;
        if *idx >= steps.len() {
            let failed = results.iter().filter(|r| r.starts_with("FAIL")).count();
            let path = format!("{dir}/results.txt");
            let _ = std::fs::write(&path, results.join("\n") + "\n");
            tracing::info!(
                "player self-test done: {} scenarios, {failed} failed",
                results.len()
            );
            std::process::exit(if failed == 0 { 0 } else { 1 });
        }
        let step = &steps[*idx];
        let pos = tick_player.mpv.get_double("time-pos").unwrap_or(0.0);
        let dur = tick_player.mpv.get_double("duration").unwrap_or(0.0);
        if *waited_ms == 0 {
            // Enter the step.
            match step.name {
                "idle-thumb-light" => {
                    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
                }
                "first-playback-web" => {
                    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
                    tick_player.start_stream(&format!("{http}/local.mp4"), None);
                }
                "local-file-plays" => {
                    tick_player.play_local(&format!("{dir}/local.mp4"), "Local", "Test");
                }
                "seek-bar" => tick_player.request_seek_fraction(0.5),
                "seek-minus-10" => {
                    *mark = pos;
                    tick_player.seek_relative(-10.0);
                }
                "pause-resume" => {
                    tick_player.toggle();
                    *mark = pos;
                }
                "http-stream-separate-audio" => {
                    tick_player.start_stream(
                        &format!("{http}/video.mp4"),
                        Some(&format!("{http}/audio.m4a")),
                    );
                }
                "http-seek" => tick_player.request_seek_fraction(0.7),
                "rapid-clicks-last-wins" => {
                    let items: Vec<QueueItem> = ["a", "b", "c"]
                        .iter()
                        .map(|n| QueueItem {
                            url: format!("{dir}/{n}.mp4"),
                            title: format!("Track {n}"),
                            artist: "Test".into(),
                            thumbnail: String::new(),
                            is_local: true,
                            is_video: true,
                        })
                        .collect();
                    tick_player.play_queue(items, 0);
                    let p = tick_player.clone();
                    glib::timeout_add_local_once(Duration::from_millis(120), move || {
                        p.play_index(1);
                        let p2 = p.clone();
                        glib::timeout_add_local_once(Duration::from_millis(120), move || {
                            p2.play_index(2);
                        });
                    });
                }
                "playlist-switch" => {
                    let dir_owned = dir.clone();
                    let mk = move |title: &str, file: &str| QueueItem {
                        url: format!("{dir_owned}/{file}"),
                        title: title.into(),
                        artist: "Test".into(),
                        thumbnail: String::new(),
                        is_local: true,
                        is_video: true,
                    };
                    tick_player.play_queue(
                        vec![mk("List1 First", "a.mp4"), mk("List1 Second", "b.mp4")],
                        0,
                    );
                    let p = tick_player.clone();
                    glib::timeout_add_local_once(Duration::from_millis(600), move || {
                        p.play_queue(
                            vec![mk("List2 First", "c.mp4"), mk("List2 Second", "a.mp4")],
                            0,
                        );
                    });
                }
                "flaky-server" => {
                    tick_player.start_stream(&format!("{http}/flaky.mp4"), None);
                }
                "orientation-miniature" => {
                    tick_player.play_local(&format!("{dir}/orient.mp4"), "Orient", "Test");
                }
                "orientation-window" => {
                    tick_player.present_video_window();
                }
                "video-window-frame" => {
                    tick_player.present_video_window();
                    tick_player.play_local(&format!("{dir}/local.mp4"), "Local", "Test");
                }
                "switch-no-reload" => {
                    // Position must keep advancing across the switch:
                    // a reload would reset it near the mark or stall.
                    *mark = pos;
                    tick_player.video_window.set_visible(false);
                    tick_player.video_window_open.set(false);
                    tick_player.update_inline();
                    let p = tick_player.clone();
                    glib::timeout_add_local_once(Duration::from_millis(300), move || {
                        p.present_video_window();
                    });
                }
                "video-window-close-reopen" => {
                    tick_player.video_window.set_visible(false);
                    let p = tick_player.clone();
                    glib::timeout_add_local_once(Duration::from_millis(600), move || {
                        p.present_video_window();
                    });
                }
                "controls-autohide" => {
                    tick_player.present_video_window();
                    tick_player.show_controls();
                }
                "pip-window" => {
                    tick_player.play_local(&format!("{dir}/local.mp4"), "Local", "Test");
                    let p = tick_player.clone();
                    glib::timeout_add_local_once(Duration::from_millis(800), move || {
                        p.minimize_to_picture_in_picture();
                    });
                }
                "controls-visible-on-open" => {
                    tick_player.restore_from_picture_in_picture();
                    tick_player.play_local(&format!("{dir}/local.mp4"), "Local", "Test");
                    tick_player.present_video_window();
                    tick_player.show_controls();
                }
                "fullscreen-toggle" => {
                    tick_player.present_video_window();
                    let p = tick_player.clone();
                    glib::timeout_add_local_once(Duration::from_millis(600), move || {
                        p.video_window.fullscreen();
                    });
                }
                _ => {}
            }
        }
        *waited_ms += 200;
        let title = tick_player.title_lbl.text().to_string();
        let passed = match step.name {
            // Idle miniature: opaque theme cover over the GL surface,
            // never the black rectangle (2026-12-28).
            "idle-thumb-cover" => {
                // Dark window background is ~36; translucent card
                // over the black surface measured near 10.
                if *waited_ms < 1000 || !tick_player.thumb_cover.is_visible() {
                    false
                } else {
                    let (bg, icon) = idle_thumb_metrics(&tick_player, &dir, "idle-thumb-dark.png");
                    bg > 25.0 && bg < 120.0 && icon > 100
                }
            }
            "idle-thumb-light" => {
                if *waited_ms < 1000 || !tick_player.thumb_cover.is_visible() {
                    false
                } else {
                    let (bg, icon) = idle_thumb_metrics(&tick_player, &dir, "idle-thumb-light.png");
                    bg > 180.0 && icon > 100
                }
            }
            "first-playback-web" => pos > 1.0 && dur > 5.0 && tick_player.file_loaded.get(),
            "local-file-plays" => {
                if pos > 1.0 {
                    let _ = std::process::Command::new("scrot")
                        .arg("-o")
                        .arg(format!("{dir}/miniature.png"))
                        .status();
                }
                pos > 1.0 && dur > 5.0
            }
            "seek-bar" => dur > 0.0 && pos > dur * 0.4,
            "seek-minus-10" => pos < *mark - 5.0,
            "pause-resume" => {
                if *waited_ms == 1000 {
                    // Still paused after ~1s: position must not run away.
                    if tick_player.mpv.get_flag("pause").unwrap_or(false) && pos < *mark + 1.5 {
                        tick_player.toggle();
                    }
                }
                *waited_ms > 1000 && pos > *mark + 0.5
            }
            "http-stream-separate-audio" => pos > 1.0 && dur > 5.0,
            "http-seek" => dur > 0.0 && pos > dur * 0.6,
            "rapid-clicks-last-wins" => {
                tick_player.index.get() == 2 && title == "Track c" && pos > 0.5
            }
            "playlist-switch" => title == "List2 First" && pos > 0.5,
            // Either it rides out the cuts and keeps playing, or the
            // error path ends the queue cleanly — never a silent freeze.
            "flaky-server" => pos > 3.0 || !tick_player.stream_active.get(),
            // Window opens with the GL surface in the overlay and a
            // non-black frame (the 2026-12-28 black-window report).
            "orientation-miniature" => {
                if pos > 1.0 && *waited_ms > 1000 {
                    let (top, bottom) =
                        orientation_in_bounds(&tick_player, &dir, "orientation-mini.png");
                    top && bottom
                } else {
                    false
                }
            }
            "orientation-window" => {
                *waited_ms > 1000
                    && tick_player.video_window_open.get()
                    && orientation_on_screen(&dir, "orientation-window.png")
            }
            "video-window-frame" => {
                let color = surface_has_color();
                if *waited_ms == 2000 {
                    let _ = std::process::Command::new("scrot")
                        .arg("-o")
                        .arg(format!("{dir}/video-window.png"))
                        .status();
                }
                tick_player.video_window_open.get() && color && pos > 0.5
            }
            "switch-no-reload" => {
                // Frame back within ~1.5s of reopening and position
                // never went backwards: no reload happened.
                *waited_ms > 600
                    && tick_player.video_window_open.get()
                    && pos >= *mark
                    && surface_has_color()
            }
            "video-window-close-reopen" => {
                *waited_ms > 1200 && tick_player.video_window_open.get() && surface_has_color()
            }
            // Audio output configured even with no speaker here: ao
            // chosen by mpv, volume restored, not muted, audio track on.
            "audio-output-props" => {
                let ao = tick_player.mpv.get_string("current-ao").unwrap_or_default();
                let ao_opt = tick_player.mpv.get_string("ao").unwrap_or_default();
                let vol = tick_player.mpv.get_double("volume").unwrap_or(0.0);
                let mute = tick_player.mpv.get_flag("mute").unwrap_or(true);
                let aid = tick_player.mpv.get_string("aid").unwrap_or_default();
                tracing::info!(
                    "audio props: ao={ao} ao_opt={ao_opt} volume={vol} mute={mute} aid={aid}"
                );
                // No sound device in this VM: current-ao stays empty and
                // aid=no while playing. What must hold everywhere is
                // volume restored, not muted, ao left on auto (PipeWire
                // on the real machine).
                vol > 0.0 && !mute && (ao_opt.is_empty() || ao_opt == "auto")
            }
            "ytdl-options" => {
                tick_player.mpv.get_flag("ytdl").unwrap_or(false)
                    && tick_player
                        .mpv
                        .get_string("ytdl-format")
                        .is_some_and(|f| f.contains("height<=480"))
            }
            "controls-autohide" => {
                // After ~2s idle: controls + title hidden; show again.
                if *waited_ms > 2600
                    && !tick_player.ov_reveal.reveals_child()
                    && !tick_player.video_toolbar.reveals_top_bars()
                {
                    tick_player.show_controls();
                    true
                } else {
                    false
                }
            }
            "pip-window" => {
                tracing::info!(
                    "pip state: active={} visible={} video={} pos={pos:.1}",
                    tick_player.pip_active.get(),
                    tick_player.pip_window.is_visible(),
                    tick_player.video_available.get()
                );
                // Frame in PiP, controls present, position advancing
                // (no reload on the way in). Always-on-top is a
                // compositor property Xvfb cannot prove.
                tick_player.pip_active.get()
                    && tick_player.pip_window.is_visible()
                    && pos > 0.5
                    && surface_red_pixels() > 2_000
            }
            "controls-visible-on-open" => {
                tick_player.ov_reveal.reveals_child()
                    && tick_player.video_toolbar.reveals_top_bars()
            }
            // Xvfb has no window manager to grant fullscreen; what
            // must hold is the window up with a live frame after the
            // request. Real fullscreen is the live check.
            "fullscreen-toggle" => {
                tick_player.video_window.is_visible() && surface_red_pixels() > 2_000
            }
            "music-url-normalized" => {
                normalize_music_url("https://music.youtube.com/watch?v=abc123&list=RDx")
                    == "https://www.youtube.com/watch?v=abc123"
            }
            _ => false,
        };
        if passed {
            results.push(format!("PASS {} (pos={pos:.1} dur={dur:.1})", step.name));
            *idx += 1;
            *waited_ms = 0;
        } else if *waited_ms > step.timeout_secs * 1000 {
            results.push(format!(
                "FAIL {} (pos={pos:.1} dur={dur:.1} title={title} index={})",
                step.name,
                tick_player.index.get()
            ));
            *idx += 1;
            *waited_ms = 0;
        }
        glib::ControlFlow::Continue
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_window_matches_aspect_no_letterbox() {
        let (w, h) = video_window_size_for_aspect(1200, 800, 16.0 / 9.0);
        assert!((f64::from(w) / f64::from(h) - 16.0 / 9.0).abs() < 0.02);
        let (w, h) = video_window_size_for_aspect(1200, 800, 4.0 / 3.0);
        assert!((f64::from(w) / f64::from(h) - 4.0 / 3.0).abs() < 0.02);
    }

    #[test]
    fn music_url_normalizes_to_youtube_watch() {
        assert_eq!(
            normalize_music_url("https://music.youtube.com/watch?v=abc123&list=RDx"),
            "https://www.youtube.com/watch?v=abc123"
        );
        assert_eq!(
            normalize_music_url("https://www.youtube.com/watch?v=abc123"),
            "https://www.youtube.com/watch?v=abc123"
        );
    }
}

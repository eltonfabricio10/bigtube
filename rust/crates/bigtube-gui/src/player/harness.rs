//! Automatic player harness (debug builds only).

#[cfg(debug_assertions)]
use std::cell::RefCell;
use std::rc::Rc;
#[cfg(debug_assertions)]
use std::time::Duration;

#[cfg(debug_assertions)]
use adw::prelude::*;
#[cfg(debug_assertions)]
use gtk::glib;

#[cfg(test)]
use super::helpers::video_window_size;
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
fn surface_has_color(_area: &gtk::GLArea) -> bool {
    // Widget snapshot cannot read back a GtkGLArea (miniature proved
    // red on screen while snapshot said black), so capture the X
    // screen and look for the red test frame.
    let path = std::env::temp_dir().join("bigtube-harness-shot.png");
    if std::process::Command::new("scrot")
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
    // A windowful of red, not just the 96x54 miniature.
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 150 && px[1] < 80 && px[2] < 80)
        .count()
        > 20_000
}

#[cfg(debug_assertions)]
fn run_self_test(player: Rc<Player>, dir: String, http: String) {
    #[derive(Clone)]
    struct Step {
        name: &'static str,
        timeout_secs: u64,
    }
    let steps = vec![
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
            name: "video-window-frame",
            timeout_secs: 15,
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
                "video-window-frame" => {
                    tick_player.present_video_window();
                    tick_player.play_local(&format!("{dir}/local.mp4"), "Local", "Test");
                }
                "controls-autohide" => {
                    tick_player.present_video_window();
                    tick_player.show_controls();
                }
                "pip-window" => {
                    tick_player.minimize_to_picture_in_picture();
                }
                "fullscreen-toggle" => {
                    tick_player.restore_from_picture_in_picture();
                    tick_player.video_window.fullscreen();
                }
                "video-window-close-reopen" => {
                    tick_player.video_window.set_visible(false);
                    let p = tick_player.clone();
                    glib::timeout_add_local_once(Duration::from_millis(600), move || {
                        p.present_video_window();
                    });
                }
                _ => {}
            }
        }
        *waited_ms += 200;
        let title = tick_player.title_lbl.text().to_string();
        let passed = match step.name {
            "local-file-plays" => {
                if pos > 1.0 {
                    let _ = std::process::Command::new("scrot")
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
            "video-window-frame" => {
                let in_overlay = tick_player.gl_area.parent().is_some_and(|parent| {
                    parent == tick_player.video_overlay.clone().upcast::<gtk::Widget>()
                });
                let color = surface_has_color(&tick_player.gl_area);
                if *waited_ms == 2000 {
                    let _ = std::process::Command::new("scrot")
                        .arg(format!("{dir}/video-window.png"))
                        .status();
                }
                tracing::info!(
                    "video window: open={} in_overlay={} color={} size={}x{}",
                    tick_player.video_window_open.get(),
                    in_overlay,
                    color,
                    tick_player.gl_area.width(),
                    tick_player.gl_area.height()
                );
                tick_player.video_window_open.get() && in_overlay && color
            }
            "video-window-close-reopen" => {
                *waited_ms > 1200
                    && tick_player.video_window_open.get()
                    && surface_has_color(&tick_player.gl_area)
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
                tick_player.pip_active.get() && tick_player.pip_window.is_visible() && pos > 0.5
            }
            "fullscreen-toggle" => tick_player.video_window.is_fullscreen(),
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

#[cfg(not(debug_assertions))]
pub(super) fn maybe_run_self_test(_player: &Rc<Player>) {}

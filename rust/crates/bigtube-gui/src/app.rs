//! Window construction, page wiring, and the search→download→progress loop.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};

use bigtube_core::config;
use bigtube_core::downloader::VideoDownloader;
use bigtube_core::progress::StatusCode;

use crate::i18n::tr;
use crate::objects::{NowPlaying, VideoObject};

mod clipboard;
mod converter;
mod data;
mod donations;
mod download_row;
mod downloads;
pub(crate) mod favorites;
mod format;
mod search;
mod settings;
mod theme;
pub(crate) mod widgets;

use clipboard::start_clipboard_monitor;
use converter::{build_converter_page, load_converter_history, load_pending_conv};
use data::{
    clear_search_history, export_history, import_history, prompt_obsolete_config, reset_all_data,
    wipe_finished_data,
};
use download_row::DownloadRow;
use downloads::{
    build_downloads_page, download_all, enqueue_common, load_download_history, next_occurrence,
    on_download_clicked, reconcile_interrupted_downloads, restore_scheduled_downloads,
    schedule_all, DownloadRequest,
};
use format::{history_status_label, location_label, media_summary_text, status_label};
use search::build_search_page;
use settings::build_settings_page;
pub(crate) use theme::apply_theme_classes;

fn is_minimized_like(state: gtk::gdk::ToplevelState, mapped: bool) -> bool {
    let minimized = state.contains(gtk::gdk::ToplevelState::MINIMIZED);
    let suspended = state.contains(gtk::gdk::ToplevelState::SUSPENDED);
    let focused = state.contains(gtk::gdk::ToplevelState::FOCUSED);

    // Some compositors report minimization as SUSPENDED or by unmapping the
    // surface, without setting MINIMIZED or updating is_active immediately.
    minimized || (suspended && !focused) || !mapped
}

#[cfg(test)]
mod pip_state_tests {
    use super::is_minimized_like;
    use gtk::gdk::ToplevelState;

    #[test]
    fn recognizes_native_minimized_state() {
        assert!(is_minimized_like(ToplevelState::MINIMIZED, true));
    }

    #[test]
    fn recognizes_unfocused_suspended_state_without_active_check() {
        assert!(is_minimized_like(ToplevelState::SUSPENDED, true));
    }

    #[test]
    fn does_not_treat_focused_suspended_window_as_minimized() {
        assert!(!is_minimized_like(
            ToplevelState::SUSPENDED | ToplevelState::FOCUSED,
            true
        ));
    }

    #[test]
    fn does_not_treat_normal_window_as_minimized() {
        assert!(!is_minimized_like(ToplevelState::empty(), true));
    }

    #[test]
    fn recognizes_unmapped_surface_without_native_minimize_flag() {
        assert!(is_minimized_like(ToplevelState::empty(), false));
    }
}
use theme::{apply_theme, comfortable_window_size};
pub(crate) use widgets::redraw_on_scroll;
use widgets::{add_page, parse_percent};

/// Translate, then escape Pango markup. Widgets like `AdwPreferencesGroup` and
/// `AdwActionRow` render their title with markup enabled, so a raw `&` (valid in
/// English source strings such as "Network & Advanced") breaks rendering. This
/// keeps those titles correct in every locale.
pub(crate) fn tr_markup(s: &str) -> String {
    glib::markup_escape_text(&tr(s)).to_string()
}

/// Message marshaled from worker threads back to the main loop.
enum UiMsg {
    Progress {
        key: String,
        percent: Option<String>,
        status: StatusCode,
        detail: Option<String>,
    },
    Started {
        key: String,
        downloader: Arc<VideoDownloader>,
    },
    /// Real codecs + on-disk size, probed after a download completes.
    MediaInfo { key: String, text: String },
    /// A recurring scheduled download just started: arm its next occurrence.
    Reschedule { info: RescheduleInfo, base_ts: f64 },
}

/// Everything needed to re-create the next occurrence of a recurring schedule.
#[derive(Clone)]
struct RescheduleInfo {
    url: String,
    title: String,
    thumbnail: String,
    uploader: String,
    format_id: String,
    ext: String,
    force_overwrite: bool,
    recurrence: String,
    // Per-video subtitle override, carried across recurring occurrences.
    subtitles: Option<bigtube_core::downloader::SubtitleOverride>,
}

struct AppState {
    window: RefCell<Option<adw::ApplicationWindow>>,
    stack: adw::ViewStack,
    toasts: adw::ToastOverlay,
    search_store: gio::ListStore,
    search_stack: gtk::Stack,
    // The search box, so the Ctrl+L shortcut can jump focus to it.
    search_entry: RefCell<Option<gtk::SearchEntry>>,
    // The collapsible header filter control (disabled when there's nothing to
    // filter), one per list page.
    search_filter: RefCell<Option<gtk::Widget>>,
    downloads_filter: RefCell<Option<gtk::Widget>>,
    converter_filter: RefCell<Option<gtk::Widget>>,
    select_mode: Cell<bool>,
    select_revealer: gtk::Revealer,
    // Header toggle that enters selection mode (disabled when there are no
    // search results to select).
    btn_select: gtk::ToggleButton,
    select_btn: gtk::Button,
    sched_selected_btn: gtk::Button,
    downloads_box: gtk::ListBox,
    downloads_stack: gtk::Stack,
    // "Clear history" header button (disabled when the list is empty).
    downloads_clear: gtk::Button,
    download_rows: RefCell<HashMap<String, DownloadRow>>,
    converter_box: gtk::ListBox,
    converter_stack: gtk::Stack,
    // "Clear history" header button (disabled when the list is empty).
    converter_clear: gtk::Button,
    // Conversions run one at a time (mirrors `converter_controller.py`): a click
    // enqueues, and each finish pumps the next. Without this they'd all run in
    // parallel threads and thrash the CPU.
    conv_active: Cell<bool>,
    conv_queue: RefCell<std::collections::VecDeque<converter::PendingConv>>,
    // Source path + cancel flag of the conversion currently running (if any)
    // and a count of live conversion worker threads — for the quit path (which
    // cancels everything and briefly waits so ffmpeg dies and its temp file is
    // removed) and for row removal (which cancels just that row's conversion).
    #[allow(clippy::type_complexity)]
    conv_cancel: RefCell<Option<(String, std::sync::Arc<std::sync::atomic::AtomicBool>)>>,
    conv_threads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    player: RefCell<Option<Rc<crate::player::Player>>>,
    busy_spinner: RefCell<gtk::DrawingArea>,
    busy_card: gtk::Box,
    // Centered "busy" card (spinner + message) shown over the whole window
    // during a background fetch, instead of a header spinner + bottom toast.
    busy_overlay: gtk::Box,
    busy_count: Cell<i32>,
    // Show the "enable cookies" guidance dialog only once per session.
    bot_block_hinted: Cell<bool>,
    // One diagnostic dialog at a time: repeated stream errors used
    // to stack modal dialogs that would not close (2026-12-28).
    error_dialog_open: Cell<bool>,
    // Generation counter for searches: each run_search bumps it, and a search's
    // continuation drops its results if another search started meanwhile — a
    // slow response must not append to (or toast over) a newer search's page.
    search_gen: Cell<u64>,
    ui_tx: async_channel::Sender<UiMsg>,
    // Paste a URL into the search entry and run the search (set by the search
    // page; used by the clipboard monitor's "paste detected link" prompt).
    #[allow(clippy::type_complexity)]
    paste_and_search: RefCell<Option<Rc<dyn Fn(String)>>>,
}

impl AppState {
    fn toast(&self, msg: &str) {
        self.toasts.add_toast(adw::Toast::new(msg));
    }

    /// True while a conversion is running or queued.
    fn has_active_conversion(&self) -> bool {
        self.conv_active.get() || !self.conv_queue.borrow().is_empty()
    }

    /// Tell the user YouTube blocked the request and how to fix it (enable
    /// browser cookies in Settings). A full dialog the first time per session,
    /// then a lighter toast on subsequent hits.
    pub(crate) fn notify_bot_block(self: &Rc<Self>) {
        if self.bot_block_hinted.get() {
            self.toast(&tr("Blocked by YouTube — enable cookies in Settings"));
            return;
        }
        self.bot_block_hinted.set(true);
        let Some(window) = self.window.borrow().clone() else {
            self.toast(&tr("Blocked by YouTube — enable cookies in Settings"));
            return;
        };
        let dialog = adw::MessageDialog::new(
            Some(&window),
            Some(&tr("Blocked by YouTube")),
            Some(&tr(
                "YouTube requires sign-in or has blocked this request. Open Settings and enable \
                 \"Cookies From Browser\" for a browser where you're signed in to YouTube.",
            )),
        );
        dialog.add_response("close", &tr("Close"));
        dialog.add_response("settings", &tr("Open Settings"));
        dialog.set_response_appearance("settings", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("settings"));
        crate::app::apply_theme_classes(&dialog);
        let state = self.clone();
        dialog.connect_response(None, move |dlg, resp| {
            if resp == "settings" {
                state.stack.set_visible_child_name("settings");
            }
            dlg.close();
        });
        dialog.present();
    }

    pub(crate) fn notify_diagnostic_error(self: &Rc<Self>, title: &str, detail: &str) {
        if self.error_dialog_open.get() {
            return;
        }
        let detail = bigtube_core::diagnostics::sanitize_error_detail(detail);
        if detail.is_empty() {
            self.toast(title);
            return;
        }
        let Some(window) = self.window.borrow().clone() else {
            self.toast(&format!("{title}: {detail}"));
            return;
        };
        let dialog = adw::MessageDialog::new(Some(&window), Some(title), Some(&detail));
        dialog.add_response("close", &tr("Close"));
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("close");
        apply_theme_classes(&dialog);
        self.error_dialog_open.set(true);
        let state = self.clone();
        dialog.connect_response(None, move |dlg, _| {
            state.error_dialog_open.set(false);
            dlg.close();
        });
        dialog.present();
    }

    /// Show the busy spinner (ref-counted across concurrent tasks).
    fn busy_begin(&self) {
        let starting = self.busy_count.get() == 0;
        if starting {
            let mut spinner = self.busy_spinner.borrow_mut();
            widgets::spinner_stop(&spinner);
            self.busy_card.remove(&*spinner);

            let fresh_spinner = widgets::make_spinner(54, [34, 64, 0, 64], false);
            self.busy_card.prepend(&fresh_spinner);
            *spinner = fresh_spinner;
        }
        self.busy_count.set(self.busy_count.get() + 1);
        self.busy_overlay.set_visible(true);
        if starting {
            widgets::spinner_start(&self.busy_spinner.borrow());
        }
    }

    fn busy_end(&self) {
        let n = (self.busy_count.get() - 1).max(0);
        self.busy_count.set(n);
        if n == 0 {
            widgets::spinner_stop(&self.busy_spinner.borrow());
            self.busy_overlay.set_visible(false);
        }
    }

    /// Recompute the "Download Selected (N)" label/sensitivity from the store.
    fn refresh_selection_count(&self) {
        let mut n = 0;
        for i in 0..self.search_store.n_items() {
            if let Some(o) = self
                .search_store
                .item(i)
                .and_then(|o| o.downcast::<VideoObject>().ok())
            {
                if o.is_selected() {
                    n += 1;
                }
            }
        }
        self.select_btn
            .set_label(&tr("Download Selected ({count})").replace("{count}", &n.to_string()));
        self.select_btn.set_sensitive(n > 0);
        self.sched_selected_btn.set_sensitive(n > 0);
    }

    fn update_downloads_empty(&self) {
        let has = self.downloads_box.first_child().is_some();
        self.downloads_stack
            .set_visible_child_name(if has { "list" } else { "empty" });
        // Nothing to clear when the list is empty.
        self.downloads_clear.set_sensitive(has);
        set_filter_enabled(&self.downloads_filter, has);
    }

    fn update_converter_empty(&self) {
        let has = self.converter_box.first_child().is_some();
        self.converter_stack
            .set_visible_child_name(if has { "list" } else { "empty" });
        self.converter_clear.set_sensitive(has);
        set_filter_enabled(&self.converter_filter, has);
    }

    fn update_search_empty(&self) {
        let has = self.search_store.n_items() > 0;
        self.search_stack
            .set_visible_child_name(if has { "list" } else { "empty" });
        // No results → can't enter selection mode; leave/cancel it if active.
        if !has {
            self.btn_select.set_active(false);
        }
        self.btn_select.set_sensitive(has);
        set_filter_enabled(&self.search_filter, has);
    }
}

/// Enable/disable a page's filter control (greys out the funnel when the list is
/// empty). A no-op until the page has stored its control.
fn set_filter_enabled(slot: &RefCell<Option<gtk::Widget>>, enabled: bool) {
    if let Some(w) = slot.borrow().as_ref() {
        w.set_sensitive(enabled);
    }
}

pub fn build_window(app: &adw::Application) {
    let stack = adw::ViewStack::new();
    let toasts = adw::ToastOverlay::new();
    let search_store = gio::ListStore::new::<VideoObject>();
    // Rows are individually carded (see DownloadRow/converter row), so the list
    // itself stays transparent and just provides spacing.
    let downloads_box = gtk::ListBox::new();
    downloads_box.set_selection_mode(gtk::SelectionMode::None);
    downloads_box.add_css_class("background");
    let converter_box = gtk::ListBox::new();
    converter_box.set_selection_mode(gtk::SelectionMode::None);
    converter_box.add_css_class("background");

    let (ui_tx, ui_rx) = async_channel::unbounded::<UiMsg>();

    let busy_spinner = widgets::make_spinner(54, [34, 64, 0, 64], false);
    let busy_card = gtk::Box::new(gtk::Orientation::Vertical, 18);

    let state = Rc::new(AppState {
        window: RefCell::new(None),
        stack: stack.clone(),
        toasts: toasts.clone(),
        search_store: search_store.clone(),
        search_stack: gtk::Stack::new(),
        search_entry: RefCell::new(None),
        search_filter: RefCell::new(None),
        downloads_filter: RefCell::new(None),
        converter_filter: RefCell::new(None),
        select_mode: Cell::new(false),
        select_revealer: gtk::Revealer::new(),
        btn_select: gtk::ToggleButton::new(),
        select_btn: gtk::Button::new(),
        sched_selected_btn: gtk::Button::new(),
        downloads_box: downloads_box.clone(),
        downloads_stack: gtk::Stack::new(),
        downloads_clear: gtk::Button::new(),
        download_rows: RefCell::new(HashMap::new()),
        converter_box: converter_box.clone(),
        converter_stack: gtk::Stack::new(),
        converter_clear: gtk::Button::new(),
        conv_active: Cell::new(false),
        conv_queue: RefCell::new(std::collections::VecDeque::new()),
        conv_cancel: RefCell::new(None),
        conv_threads: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        player: RefCell::new(None),
        busy_spinner: RefCell::new(busy_spinner),
        busy_card,
        busy_overlay: gtk::Box::new(gtk::Orientation::Vertical, 14),
        busy_count: Cell::new(0),
        bot_block_hinted: Cell::new(false),
        error_dialog_open: Cell::new(false),
        search_gen: Cell::new(0),
        ui_tx,
        paste_and_search: RefCell::new(None),
    });

    // Pages.
    let search_page = build_search_page(&state);
    let downloads_page = build_downloads_page(&state);
    let converter_page = build_converter_page(&state);
    let settings_page = build_settings_page(&state);

    add_page(
        &stack,
        &search_page,
        "search",
        &tr("Search"),
        "bigtube-system-search-symbolic",
    );
    add_page(
        &stack,
        &downloads_page,
        "downloads",
        &tr("Downloads"),
        "bigtube-download-symbolic",
    );
    add_page(
        &stack,
        &converter_page,
        "converter",
        &tr("Converter"),
        "bigtube-view-refresh-symbolic",
    );
    add_page(
        &stack,
        &settings_page,
        "settings",
        &tr("Settings"),
        "bigtube-emblem-system-symbolic",
    );

    let switcher = adw::ViewSwitcher::builder()
        .stack(&stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .build();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&switcher));

    // Primary (hamburger) menu: About / Quit.
    let menu = gio::Menu::new();
    menu.append(Some(&tr("About")), Some("app.about"));
    menu.append(Some(&tr("Donations")), Some("app.donate"));
    menu.append(Some(&tr("Quit")), Some("app.quit"));
    let menu_btn = gtk::MenuButton::new();
    menu_btn.set_icon_name("bigtube-open-menu-symbolic");
    menu_btn.set_menu_model(Some(&menu));
    header.pack_end(&menu_btn);
    setup_app_actions(app);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    // Narrow-window navigation: a bottom view-switcher bar (auto-reveals).
    let switcher_bar = adw::ViewSwitcherBar::builder().stack(&stack).build();
    toolbar.add_bottom_bar(&switcher_bar);

    // Busy overlay: a dimmed scrim covering the whole window during a background
    // fetch, with a spinner + message card floating centered on top (replaces
    // the old header spinner and "Processing…" toast). Shown/hidden by
    // busy_begin/busy_end. The scrim is modal — it intercepts clicks while the
    // fetch runs (which always ends, via success or error).
    {
        let scrim = &state.busy_overlay;
        scrim.set_halign(gtk::Align::Fill);
        scrim.set_valign(gtk::Align::Fill);
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.add_css_class("busy-dim");
        scrim.set_visible(false);

        let card = &state.busy_card;
        card.set_halign(gtk::Align::Center);
        card.set_valign(gtk::Align::Center);
        // In a vertical box a single child packs to the TOP; vexpand gives the
        // card the full height so valign=Center actually centers it vertically.
        card.set_vexpand(true);
        card.add_css_class("busy-card");
        let spinner = state.busy_spinner.borrow().clone();
        let label = gtk::Label::new(Some(&tr("Processing...")));
        label.add_css_class("title-2");
        label.set_margin_bottom(34);
        card.append(&spinner);
        card.append(&label);
        scrim.append(card);
    }
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&toolbar));
    overlay.add_overlay(&state.busy_overlay);
    toasts.set_child(Some(&overlay));

    // Size the window to a comfortable fraction of the monitor.
    let (win_w, win_h) = comfortable_window_size();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("BigTube")
        .default_width(win_w)
        .default_height(win_h)
        .width_request(360)
        .height_request(480)
        .content(&toasts)
        .build();

    apply_theme(&window);
    state.window.replace(Some(window.clone()));
    sync_transient_windows_with_main(app, &window);

    // Flush debounced config writes after player shutdown, which may persist
    // the final PiP dimensions.
    let shutdown_state = Rc::downgrade(&state);
    app.connect_shutdown(move |_| {
        if let Some(state) = shutdown_state.upgrade() {
            if let Some(player) = state.player.borrow().as_ref() {
                player.shutdown();
            }
        }
    });
    let close_state = Rc::downgrade(&state);
    let close_app = window.application();
    window.connect_close_request(move |win| {
        // Signal any in-flight downloads AND conversions to stop and clean their
        // partials, so a quit mid-work doesn't orphan the yt-dlp/aria2c/ffmpeg
        // child or leave `.part`/`.aria2`/`.bigtube-conv.*` garbage. Hide the
        // window first so it vanishes instantly, then give the workers a brief
        // bounded moment to SIGTERM their children and delete the partials
        // before we exit. Returns at once when nothing is running, so a normal
        // quit isn't delayed. (Startup sweeps — `reconcile_interrupted_downloads`
        // and `converter::sweep_conv_temps` — catch whatever a hard kill skips.)
        let mgr = bigtube_core::download_manager::global();
        mgr.cancel_all();
        let st = close_state.upgrade();
        if let Some(st) = &st {
            converter::cancel_all_conversions(st);
            if let Some(player) = st.player.borrow().as_ref() {
                player.shutdown();
            }
        }
        config_saver().flush();
        win.set_visible(false);
        mgr.wait_for_idle(std::time::Duration::from_millis(1500));
        if let Some(st) = &st {
            // ffmpeg gets SIGTERM within 200ms of the flag and usually dies
            // instantly; 2.5s covers the SIGKILL escalation worst case.
            converter::wait_conversions_idle(st, std::time::Duration::from_millis(2500));
        }
        // "Clear All Data on Exit": wipe the history/finished-item stores (never
        // the config itself) so the next launch starts empty.
        if config::global()
            .read()
            .map(|c| c.get_bool("auto_clear_finished"))
            .unwrap_or(false)
        {
            wipe_finished_data();
        }
        if let Some(app) = &close_app {
            app.quit();
        }
        glib::Propagation::Proceed
    });

    // Window-level keyboard shortcuts: Ctrl+L focuses search; Ctrl+1..4 switch
    // tabs. (Dialogs keep handling Esc natively.)
    {
        let controller = gtk::ShortcutController::new();
        controller.set_scope(gtk::ShortcutScope::Global);
        fn add(c: &gtk::ShortcutController, accel: &str, cb: impl Fn() + 'static) {
            if let Some(trigger) = gtk::ShortcutTrigger::parse_string(accel) {
                let action = gtk::CallbackAction::new(move |_, _| {
                    cb();
                    glib::Propagation::Stop
                });
                c.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(action)));
            }
        }
        let tab = |name: &'static str| {
            let state = state.clone();
            move || state.stack.set_visible_child_name(name)
        };
        add(&controller, "<Control>1", tab("search"));
        add(&controller, "<Control>2", tab("downloads"));
        add(&controller, "<Control>3", tab("converter"));
        add(&controller, "<Control>4", tab("settings"));
        {
            let state = state.clone();
            add(&controller, "<Control>l", move || {
                state.stack.set_visible_child_name("search");
                if let Some(e) = state.search_entry.borrow().as_ref() {
                    e.grab_focus();
                }
            });
        }
        window.add_controller(controller);
    }

    // Space toggles the player's play/pause from anywhere in the window —
    // except while a text field is focused, where Space must insert a space.
    {
        let state = state.clone();
        let win = window.clone();
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gtk::gdk::Key::space {
                let editing = GtkWindowExt::focus(&win)
                    .map(|w| w.is::<gtk::Text>())
                    .unwrap_or(false);
                if !editing {
                    if let Some(p) = state.player.borrow().as_ref() {
                        p.toggle_from_shortcut();
                        return glib::Propagation::Stop;
                    }
                }
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key);
    }

    // Player + bottom transport bar. Flat bottom area so the player's rounded
    // card visibly floats instead of sitting in a styled toolbar strip. The
    // player is optional: if its GStreamer video stack is missing we skip the
    // transport bar and leave `state.player` None (playback attempts no-op with
    // a toast), so the app still runs for downloads/conversion.
    toolbar.set_bottom_bar_style(adw::ToolbarStyle::Flat);
    let weak_state = Rc::downgrade(&state);
    let on_stream_error = Rc::new(move |error| {
        let Some(state) = weak_state.upgrade() else {
            return;
        };
        match error {
            bigtube_core::player::StreamError::AccessBlocked => state.notify_bot_block(),
            bigtube_core::player::StreamError::FormatUnavailable(detail) => {
                state.notify_diagnostic_error(&tr("Requested format is not available!"), &detail)
            }
            bigtube_core::player::StreamError::ExtractionFailed(detail) => {
                let title = if bigtube_core::diagnostics::is_network_error(&detail) {
                    tr("Network Error!")
                } else {
                    tr("Unknown Error!")
                };
                state.notify_diagnostic_error(&title, &detail);
            }
        }
    });
    if let Some((player, player_bar)) = crate::player::build(&window, on_stream_error) {
        toolbar.add_bottom_bar(&player_bar);
        state.player.replace(Some(player));
    }

    // Use the native toplevel state rather than focus changes: losing focus is
    // not the same as minimizing the application.
    let weak_state = Rc::downgrade(&state);
    window.connect_realize(move |win| {
        let Some(surface) = win.surface() else {
            return;
        };
        let Some(toplevel) = surface.downcast_ref::<gtk::gdk::Toplevel>() else {
            return;
        };
        let pending_check = Rc::new(Cell::new(false));
        let schedule_pip_check: Rc<dyn Fn()> = {
            let win = win.clone();
            let weak_state = weak_state.clone();
            let pending_check = pending_check.clone();
            Rc::new(move || {
                if pending_check.replace(true) {
                    return;
                }

                let win = win.clone();
                let weak_state = weak_state.clone();
                let pending_check = pending_check.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(120), move || {
                    pending_check.set(false);
                    let Some(state) = weak_state.upgrade() else {
                        return;
                    };
                    let state_flags = win
                        .surface()
                        .and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok())
                        .map(|toplevel| toplevel.state())
                        .unwrap_or_else(gtk::gdk::ToplevelState::empty);
                    let active = win.is_active();
                    let mapped = win.is_mapped();
                    let visible = win.is_visible();
                    let minimized_like = is_minimized_like(state_flags, mapped);
                    let enabled = config::global()
                        .read()
                        .map(|cfg| cfg.get_bool("player_pip_on_minimize"))
                        .unwrap_or(false);

                    tracing::debug!(
                        "pip state-check: flags={state_flags:?} minimized_like={minimized_like} mapped={mapped} active={active} visible={visible} enabled={enabled}",
                    );

                    let player = state.player.borrow();
                    if let Some(player) = player.as_ref() {
                        let pip_active = player.is_picture_in_picture_active();
                        if !enabled && pip_active {
                            tracing::info!(
                                "pip action: restore_from_picture_in_picture (feature disabled)"
                            );
                            player.restore_from_picture_in_picture();
                        } else if enabled && visible && minimized_like && !pip_active {
                            tracing::info!("pip action: minimize_to_picture_in_picture");
                            player.minimize_to_picture_in_picture();
                        } else if enabled
                            && active
                            && !minimized_like
                            && visible
                            && pip_active
                        {
                            tracing::info!(
                                "pip action: restore_from_picture_in_picture (window restored)"
                            );
                            player.restore_from_picture_in_picture();
                        }
                    }
                });
            })
        };

        let schedule_from_state = schedule_pip_check.clone();
        toplevel.connect_notify_local(Some("state"), move |_, _| schedule_from_state());
        let schedule_from_active = schedule_pip_check.clone();
        win.connect_is_active_notify(move |_| schedule_from_active());
        let schedule_from_map = schedule_pip_check.clone();
        win.connect_map(move |_| schedule_from_map());
        win.connect_unmap(move |_| schedule_pip_check());
    });

    // Main-thread UI update loop.
    let state_for_loop = state.clone();
    glib::spawn_future_local(async move {
        while let Ok(msg) = ui_rx.recv().await {
            match msg {
                UiMsg::Progress {
                    key,
                    percent,
                    status,
                    detail,
                } => {
                    let info = state_for_loop.download_rows.borrow().get(&key).map(|row| {
                        row.update(percent.as_deref(), status, detail.as_deref());
                        (row.file_path.borrow().clone(), row.is_paused.get())
                    });
                    if status == StatusCode::BotBlocked {
                        state_for_loop.notify_bot_block();
                    }
                    // On completion: either auto-remove the finished row (opt-in,
                    // "remove when complete") or probe the real file (codecs +
                    // on-disk size) off-thread and show it as the row's status.
                    if status == StatusCode::Completed {
                        // Opt-in desktop notification (the file name as the body).
                        if config::global()
                            .read()
                            .map(|c| c.get_bool("system_notifications"))
                            .unwrap_or(false)
                        {
                            if let Some(gapp) = gio::Application::default() {
                                // Title is the app name; the body says what happened
                                // ("Download complete" + the file name).
                                let note = gio::Notification::new("BigTube");
                                let body = match &info {
                                    Some((path, _)) => {
                                        match std::path::Path::new(path).file_name() {
                                            Some(name) => format!(
                                                "{}\n{}",
                                                tr("Download complete"),
                                                name.to_string_lossy()
                                            ),
                                            None => tr("Download complete"),
                                        }
                                    }
                                    None => tr("Download complete"),
                                };
                                note.set_body(Some(&body));
                                gapp.send_notification(None, &note);
                            }
                        }
                        let remove = config::global()
                            .read()
                            .map(|c| c.get_bool("remove_on_complete"))
                            .unwrap_or(false);
                        if remove {
                            if let Some((path, _)) = &info {
                                if !path.is_empty() {
                                    bigtube_core::history::remove_entry_now(&history_path(), path);
                                }
                            }
                            if let Some(row) =
                                state_for_loop.download_rows.borrow_mut().remove(&key)
                            {
                                remove_list_card(&state_for_loop.downloads_box, &row.container);
                            }
                            state_for_loop.update_downloads_empty();
                        } else if let Some(path) = info
                            .as_ref()
                            .map(|(p, _)| p.clone())
                            .filter(|p| !p.is_empty())
                        {
                            let tx = state_for_loop.ui_tx.clone();
                            let key = key.clone();
                            std::thread::spawn(move || {
                                let s = bigtube_core::converter::probe_media_summary(&path);
                                let text = media_summary_text(&s, &path);
                                if !text.is_empty() {
                                    let _ = tx.send_blocking(UiMsg::MediaInfo { key, text });
                                }
                            });
                        }
                    }
                    // A REAL cancel (not a pause): the core already deleted the
                    // partial files. Drop the row + history entry only when
                    // "remove when cancelled" is on; otherwise the row was just
                    // reset to its initial, restartable state by `update`.
                    if status == StatusCode::Cancelled {
                        let remove = config::global()
                            .read()
                            .map(|c| c.get_bool("remove_on_cancel"))
                            .unwrap_or(false);
                        if remove {
                            if let Some((path, paused)) = &info {
                                if !paused {
                                    if !path.is_empty() {
                                        bigtube_core::history::remove_entry_now(
                                            &history_path(),
                                            path,
                                        );
                                    }
                                    if let Some(row) =
                                        state_for_loop.download_rows.borrow_mut().remove(&key)
                                    {
                                        remove_list_card(
                                            &state_for_loop.downloads_box,
                                            &row.container,
                                        );
                                    }
                                    state_for_loop.update_downloads_empty();
                                }
                            }
                        }
                    }
                    // Bot block — guide the user to enable cookies once.
                    if status == StatusCode::BotBlocked {
                        state_for_loop.notify_bot_block();
                    }
                }
                UiMsg::Started { key, downloader } => {
                    if let Some(row) = state_for_loop.download_rows.borrow().get(&key) {
                        row.downloader.replace(Some(downloader));
                        // Once it's actually downloading it's no longer editable.
                        row.edit.set_visible(false);
                        row.sched_id.replace(None);
                    }
                }
                UiMsg::MediaInfo { key, text } => {
                    if let Some(row) = state_for_loop.download_rows.borrow().get(&key) {
                        // Show the real codecs/resolution/size at the bottom-left
                        // (the `detail` line), leaving the header status as "Done".
                        row.detail.set_text(&text);
                        row.detail.set_visible(true);
                        // Persist it so the row shows the same summary after restart.
                        let fp = row.file_path.borrow().clone();
                        if !fp.is_empty() {
                            bigtube_core::history::set_media_summary_now(
                                &history_path(),
                                &fp,
                                &text,
                            );
                        }
                    }
                }
                UiMsg::Reschedule { info, base_ts } => {
                    // Compute the next instant after now and enqueue a fresh
                    // scheduled download (new id, persisted) that will itself
                    // arm the occurrence after it — the chain self-perpetuates.
                    let now = now_epoch_secs();
                    if let Some(next_ts) = next_occurrence(base_ts, &info.recurrence, now) {
                        let req = DownloadRequest {
                            url: info.url.clone(),
                            title: info.title.clone(),
                            thumbnail: info.thumbnail.clone(),
                            uploader: info.uploader.clone(),
                            format_id: info.format_id.clone(),
                            ext: info.ext.clone(),
                            subtitles: info.subtitles.clone(),
                        };
                        enqueue_common(
                            &state_for_loop,
                            &req,
                            Some(next_ts),
                            info.force_overwrite,
                            None,
                            None,
                            &info.recurrence,
                        );
                    }
                }
            }
        }
    });

    // Clean up any download cut off by a previous quit/crash (delete its
    // partials, mark the entry retryable) before rendering the history, and
    // any `.bigtube-conv.*` temp a killed conversion left behind.
    reconcile_interrupted_downloads();
    converter::sweep_conv_temps();
    // Restore persisted download / converter history into their lists.
    load_download_history(&state);
    load_converter_history(&state);
    // Re-add converter items that were queued but never converted.
    load_pending_conv(&state);
    // Recreate persisted scheduled downloads (re-arming their timers, or running
    // immediately any whose time passed while the app was closed).
    restore_scheduled_downloads(&state);
    // Trim the on-disk thumbnail cache off the main thread so it can't grow
    // without bound over many browsing sessions.
    std::thread::spawn(crate::row::prune_thumbnail_cache);

    // Always run the monitor; it honours the live `monitor_clipboard` setting.
    start_clipboard_monitor(&state);

    // Optional background check: install missing components and flag a yt-dlp
    // update. Off the UI thread so it never delays the window appearing.
    start_update_check(&state);

    // Keyboard focus follows the active tab: land on the search field when the
    // Search page is shown (including at startup), and clear focus elsewhere so
    // the compact header filter never grabs it (e.g. on the Downloads tab).
    {
        let state_cb = state.clone();
        let window_cb = window.clone();
        state.stack.connect_visible_child_name_notify(move |stack| {
            if stack.visible_child_name().as_deref() == Some("search") {
                if let Some(e) = state_cb.search_entry.borrow().as_ref() {
                    e.grab_focus();
                }
            } else {
                gtk::prelude::GtkWindowExt::set_focus(&window_cb, gtk::Widget::NONE);
            }
        });
    }

    window.present();
    // Initial tab is Search → focus the search field, not the header filter.
    let initial_entry = state.search_entry.borrow().clone();
    if let Some(e) = initial_entry {
        e.grab_focus();
    }
    prompt_obsolete_config(&state);
}

fn is_transient_to_main(window: &gtk::Window, main: &gtk::Window) -> bool {
    let mut parent = window.transient_for();
    while let Some(current) = parent {
        if current == *main {
            return true;
        }
        parent = current.transient_for();
    }
    false
}

fn sync_transient_windows_with_main(app: &adw::Application, main: &adw::ApplicationWindow) {
    let app = app.downgrade();
    let main = main.downgrade();
    let hidden_windows: Rc<RefCell<Vec<glib::WeakRef<gtk::Window>>>> =
        Rc::new(RefCell::new(Vec::new()));
    let was_minimized = Rc::new(Cell::new(false));

    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        let (Some(app), Some(main)) = (app.upgrade(), main.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        let main_window: gtk::Window = main.clone().upcast();
        let state = main_window
            .surface()
            .and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok())
            .map(|toplevel| toplevel.state())
            .unwrap_or_else(gtk::gdk::ToplevelState::empty);
        let minimized = is_minimized_like(state, main_window.is_mapped());

        if minimized {
            was_minimized.set(true);
            let mut hidden = hidden_windows.borrow_mut();
            for window in app.windows() {
                if window != main_window
                    && window.is_visible()
                    && is_transient_to_main(&window, &main_window)
                {
                    if !hidden
                        .iter()
                        .filter_map(glib::WeakRef::upgrade)
                        .any(|hidden| hidden == window)
                    {
                        let weak = glib::WeakRef::new();
                        weak.set(Some(&window));
                        hidden.push(weak);
                    }
                    window.set_visible(false);
                }
            }
        } else if !minimized && was_minimized.replace(false) {
            let windows = std::mem::take(&mut *hidden_windows.borrow_mut());
            for window in windows.into_iter().filter_map(|window| window.upgrade()) {
                window.present();
            }
        }

        glib::ControlFlow::Continue
    });
}

/// On launch (when `check_updates_on_startup` is on), make sure yt-dlp/deno are
/// present and notify if a newer yt-dlp exists. Fully background — startup is
/// never blocked, and any network failure is silent.
fn start_update_check(state: &Rc<AppState>) {
    if !config::global()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get_bool("check_updates_on_startup")
    {
        return;
    }
    let (yt_dlp, deno) = {
        let c = config::global().read().unwrap_or_else(|e| e.into_inner());
        (c.yt_dlp_path.clone(), c.deno_path.clone())
    };

    struct UpdateMsg {
        installed: bool,
        check: bigtube_core::updater::UpdateCheck,
    }
    let (tx, rx) = async_channel::bounded::<UpdateMsg>(1);
    std::thread::spawn(move || {
        // Download whichever binary is missing first (fresh install), then
        // compare the installed yt-dlp against the latest release.
        let installed = !yt_dlp.exists() || !deno.exists();
        bigtube_core::updater::ensure_exists(&yt_dlp, &deno);
        let check = bigtube_core::updater::check_yt_dlp_update(&yt_dlp);
        let _ = tx.send_blocking(UpdateMsg { installed, check });
    });

    let state = state.clone();
    glib::spawn_future_local(async move {
        if let Ok(msg) = rx.recv().await {
            if msg.installed {
                state.toast(&tr("Components installed successfully! ✅"));
            } else if msg.check.update_available() {
                let latest = msg.check.latest.unwrap_or_default();
                // Actionable toast: an "Update" button opens the progress dialog.
                // Persist it (timeout 0) so the user can act on it in their time.
                let toast =
                    adw::Toast::new(&format!("{} ({latest})", tr("yt-dlp update available")));
                toast.set_button_label(Some(&tr("Update")));
                toast.set_timeout(0);
                let st = state.clone();
                toast.connect_button_clicked(move |_| {
                    run_update_with_dialog(&st, None, None);
                });
                state.toasts.add_toast(toast);
            }
        }
    });
}

/// Register the app-scoped `about` / `quit` actions used by the primary menu.
fn setup_app_actions(app: &adw::Application) {
    let quit = gio::SimpleAction::new("quit", None);
    {
        let app = app.clone();
        quit.connect_activate(move |_, _| app.quit());
    }
    app.add_action(&quit);

    let about = gio::SimpleAction::new("about", None);
    {
        let app = app.clone();
        about.connect_activate(move |_, _| {
            let dialog = adw::AboutDialog::builder()
                .application_name("BigTube")
                .application_icon("bigtube")
                .developer_name("Elton Fabricio a.k.a eltonff")
                .version(env!("CARGO_PKG_VERSION"))
                .license_type(gtk::License::MitX11)
                .website("https://github.com/eltonfabricio10/bigtube")
                .issue_url("https://github.com/eltonfabricio10/bigtube/issues")
                .build();
            dialog.present(app.active_window().as_ref());
        });
    }
    app.add_action(&about);

    let donate = gio::SimpleAction::new("donate", None);
    {
        let app = app.clone();
        donate.connect_activate(move |_, _| {
            if let Some(win) = app
                .windows()
                .into_iter()
                .find_map(|window| window.downcast::<adw::ApplicationWindow>().ok())
            {
                donations::show_donations_dialog(&win);
            }
        });
    }
    app.add_action(&donate);
}

const QUALITY_OPTIONS: [(&str, bigtube_core::enums::VideoQuality); 16] = {
    use bigtube_core::enums::VideoQuality::*;
    [
        ("Ask Every Time", Ask),
        ("Best (MKV)", Best),
        ("4K (2160p)", P2160),
        ("2K (1440p)", P1440),
        ("Full HD (1080p)", P1080),
        ("HD (720p)", P720),
        ("SD (480p)", P480),
        ("Low Definition (360p)", P360),
        ("Very Low (240p)", P240),
        ("Lowest (144p)", P144),
        ("Audio (MP3)", AudioMp3),
        ("Audio (M4A)", AudioM4a),
        ("Audio (Opus)", AudioOpus),
        ("Audio (FLAC)", AudioFlac),
        ("Audio (WAV)", AudioWav),
        ("Audio (AAC)", AudioAac),
    ]
};

/// Debounced config writer: a slider drag fires dozens of value-changed events,
/// and a synchronous save per tick means dozens of atomic disk writes. Coalesce
/// them into one write ~0.8s after the last change. Flushed on close/restart.
pub(crate) fn config_saver() -> &'static bigtube_core::debounce::Debouncer {
    static SAVER: std::sync::OnceLock<bigtube_core::debounce::Debouncer> =
        std::sync::OnceLock::new();
    SAVER.get_or_init(|| {
        bigtube_core::debounce::Debouncer::new(std::time::Duration::from_millis(800), || {
            if let Ok(c) = config::global().read() {
                c.save();
            }
        })
    })
}

/// Give an icon-only widget an accessible *name*. A tooltip alone is exposed as
/// a description, so screen readers otherwise announce just "button". Pair this
/// with `set_tooltip_text` on every icon-only control.
pub(crate) fn a11y_label(w: &impl IsA<gtk::Accessible>, label: &str) {
    w.update_property(&[gtk::accessible::Property::Label(label)]);
}

/// qdata key holding a row's lowercased searchable text for the list filter.
const FILTER_KEY: &str = "bigtube-filter-key";

/// A collapsible list filter for a page header: a funnel icon button that, when
/// clicked, swaps to a small text entry (focused) to type into. It collapses
/// back to the icon on Escape or when clicking outside the filter and its
/// associated results. Interacting with a filtered result keeps the filter.
/// Returns the control widget (place it in the header) and the inner entry (wire
/// its `connect_search_changed` to drive the actual filtering).
pub(crate) fn make_filter_control(
    results: &impl IsA<gtk::Widget>,
) -> (gtk::Widget, gtk::SearchEntry) {
    let entry = gtk::SearchEntry::new();
    entry.set_placeholder_text(Some(&tr("Filter…")));
    entry.set_max_width_chars(14);
    entry.set_width_chars(10);
    entry.set_valign(gtk::Align::Center);
    a11y_label(&entry, &tr("Filter…"));

    let button = gtk::Button::from_icon_name("bigtube-filter-symbolic");
    button.add_css_class("flat");
    button.set_tooltip_text(Some(&tr("Filter")));
    a11y_label(&button, &tr("Filter"));

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_valign(gtk::Align::Center);
    stack.set_halign(gtk::Align::End);
    // Size to the visible child, not the widest one — otherwise the collapsed
    // icon would float at the left of the entry's reserved width (far from the
    // corner) instead of hugging the right edge.
    stack.set_hhomogeneous(false);
    stack.add_named(&button, Some("icon"));
    stack.add_named(&entry, Some("entry"));
    stack.set_visible_child_name("icon");

    // Click the funnel → reveal the entry and focus it.
    {
        let stack = stack.clone();
        let entry = entry.clone();
        button.connect_clicked(move |_| {
            stack.set_visible_child_name("entry");
            entry.grab_focus();
        });
    }
    // Escape clears the filter and collapses back to the icon.
    {
        let stack = stack.clone();
        entry.connect_stop_search(move |e| {
            e.set_text("");
            stack.set_visible_child_name("icon");
        });
    }
    // Reset on clicks outside both the filter and its results. In particular,
    // row actions must not clear the filter before their click handlers run.
    // Wired on first realize, when the widget is attached to its window.
    {
        let stack_for_gesture = stack.clone();
        let entry = entry.clone();
        let results = results.clone().upcast::<gtk::Widget>();
        let wired = std::rc::Rc::new(std::cell::Cell::new(false));
        stack.connect_realize(move |s| {
            if wired.replace(true) {
                return;
            }
            let Some(root) = s.root() else {
                wired.set(false);
                return;
            };
            let stack = stack_for_gesture.clone();
            let gesture = gtk::GestureClick::new();
            gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
            let entry = entry.clone();
            let results = results.clone();
            gesture.connect_pressed(move |g, _, x, y| {
                if stack.visible_child_name().as_deref() != Some("entry") {
                    return;
                }
                let Some(root) = g.widget() else { return };
                let inside_filter_or_results =
                    root.pick(x, y, gtk::PickFlags::DEFAULT).is_some_and(|w| {
                        w == *entry.upcast_ref::<gtk::Widget>()
                            || w.is_ancestor(&entry)
                            || w == results
                            || w.is_ancestor(&results)
                    });
                if !inside_filter_or_results {
                    if !entry.text().is_empty() {
                        entry.set_text("");
                    }
                    stack.set_visible_child_name("icon");
                }
            });
            root.add_controller(gesture);
        });
    }

    (stack.upcast(), entry)
}

/// Tag a `ListBox` child with the text the filter entry matches against. Stored
/// lowercased so the filter can do a case-insensitive substring test cheaply.
pub(crate) fn set_row_filter_key(w: &impl IsA<gtk::Widget>, text: &str) {
    unsafe {
        w.upcast_ref::<gtk::Widget>()
            .set_data::<String>(FILTER_KEY, text.to_lowercase());
    }
}

/// Read the filter key tagged onto a `ListBox` row's child (empty if none).
fn row_filter_key(row: &gtk::ListBoxRow) -> String {
    let Some(child) = row.child() else {
        return String::new();
    };
    unsafe {
        child
            .data::<String>(FILTER_KEY)
            .map(|p| p.as_ref().clone())
            .unwrap_or_default()
    }
}

/// Wire a filter entry to a `ListBox`: typing narrows the visible rows to those
/// whose tagged key contains the (lowercased) needle. Rows without a key always
/// show (e.g. nothing to hide before any text is entered).
pub(crate) fn wire_listbox_filter(entry: &gtk::SearchEntry, listbox: &gtk::ListBox) {
    let needle = Rc::new(RefCell::new(String::new()));
    let f_needle = needle.clone();
    listbox.set_filter_func(move |row| {
        let n = f_needle.borrow();
        n.is_empty() || row_filter_key(row).contains(n.as_str())
    });
    let listbox = listbox.clone();
    entry.connect_search_changed(move |e| {
        needle.replace(e.text().to_lowercase());
        listbox.invalidate_filter();
    });
}

/// Configured cap for the downloads history list (>= 1).
fn max_download_history() -> usize {
    config::global()
        .read()
        .map(|c| c.get_i64("max_download_history"))
        .unwrap_or(100)
        .max(1) as usize
}

/// Configured cap for the converter history list (>= 1).
fn max_converter_history() -> usize {
    config::global()
        .read()
        .map(|c| c.get_i64("max_converter_history"))
        .unwrap_or(50)
        .max(1) as usize
}

fn set_cfg(key: &str, value: serde_json::Value) {
    let changed = config::global()
        .write()
        .map(|mut c| c.set_mem(key, value))
        .unwrap_or(false);
    if changed {
        config_saver().touch();
    }
}

/// History file path under the app config dir (mirrors `reset_all`'s targets).
fn history_path() -> std::path::PathBuf {
    bigtube_core::paths::config_dir().join("history.json")
}

/// Path to the persisted scheduled-downloads file (`scheduled_downloads.py`).
fn scheduled_downloads_path() -> std::path::PathBuf {
    bigtube_core::paths::config_dir().join("scheduled_downloads.json")
}

/// Current Unix time in seconds (for comparing against `scheduled_time`).
fn now_epoch_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn refresh_version_subtitle(row: &adw::ActionRow) {
    let yt_dlp = config::global()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .yt_dlp_path
        .clone();
    let (tx, rx) = async_channel::bounded::<String>(1);
    std::thread::spawn(move || {
        let v =
            bigtube_core::updater::get_local_version(&yt_dlp).unwrap_or_else(|| "?".to_string());
        let _ = tx.send_blocking(v);
    });
    let row = row.clone();
    glib::spawn_future_local(async move {
        if let Ok(v) = rx.recv().await {
            row.set_subtitle(&format!("yt-dlp v{v}"));
        }
    });
}

/// Human-readable size in MiB (e.g. `12.3 MiB`) for the update dialog's detail.
fn human_mb(n: u64) -> String {
    format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
}

/// The two download phases of a component update, rendered to labels on the UI
/// thread (so no `tr()` runs on the worker thread).
enum UpdatePhase {
    YtDlp,
    Deno,
}

/// Messages from the update worker thread to the progress dialog.
enum UpdateMsg {
    Phase(UpdatePhase),
    Progress {
        done: u64,
        total: Option<u64>,
    },
    Done {
        yt_ok: bool,
        deno_ok: bool,
        ver: String,
    },
}

/// Update yt-dlp + deno behind a modal progress dialog with a live progress bar.
/// `version_row` (Settings' "Current Version" row) is refreshed on success;
/// `on_finish` re-enables the caller's button when the run ends.
fn run_update_with_dialog(
    state: &Rc<AppState>,
    version_row: Option<adw::ActionRow>,
    on_finish: Option<Rc<dyn Fn()>>,
) {
    let (yt_dlp, deno) = {
        let cfg = config::global().read().unwrap_or_else(|e| e.into_inner());
        (cfg.yt_dlp_path.clone(), cfg.deno_path.clone())
    };

    // Modal dialog: icon + status label + progress bar + size detail, plus a
    // Close button revealed only once the run finishes.
    let win = adw::Window::builder()
        .modal(true)
        .resizable(false)
        .default_width(420)
        .title(tr("Updating Components"))
        .build();
    if let Some(p) = state.window.borrow().as_ref() {
        win.set_transient_for(Some(p));
    }
    apply_theme_classes(&win);

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    // Hide the window close button while writing the binaries.
    header.set_show_end_title_buttons(false);
    toolbar.add_top_bar(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 16);
    content.set_margin_top(24);
    content.set_margin_bottom(24);
    content.set_margin_start(24);
    content.set_margin_end(24);

    let icon = gtk::Image::from_icon_name("bigtube-software-update-symbolic");
    icon.set_pixel_size(48);
    let status = gtk::Label::new(Some(&tr("Preparing…")));
    status.add_css_class("title-3");
    let progress = gtk::ProgressBar::new();
    progress.set_show_text(true);
    progress.set_hexpand(true);
    let detail = gtk::Label::new(None);
    detail.add_css_class("dim-label");
    detail.add_css_class("caption");
    let close_btn = gtk::Button::with_label(&tr("Close"));
    close_btn.set_halign(gtk::Align::Center);
    close_btn.add_css_class("pill");
    close_btn.set_visible(false);
    for w in [
        icon.upcast_ref::<gtk::Widget>(),
        status.upcast_ref(),
        progress.upcast_ref(),
        detail.upcast_ref(),
        close_btn.upcast_ref(),
    ] {
        content.append(w);
    }
    toolbar.set_content(Some(&content));
    win.set_content(Some(&toolbar));
    {
        let win = win.clone();
        close_btn.connect_clicked(move |_| win.close());
    }
    win.present();

    // Worker: yt-dlp then deno, streaming byte progress over the channel.
    let (tx, rx) = async_channel::unbounded::<UpdateMsg>();
    std::thread::spawn(move || {
        let _ = tx.send_blocking(UpdateMsg::Phase(UpdatePhase::YtDlp));
        let txp = tx.clone();
        let (yt_ok, ver) =
            bigtube_core::updater::update_yt_dlp_with_progress(&yt_dlp, &mut |done, total| {
                let _ = txp.send_blocking(UpdateMsg::Progress { done, total });
            });
        let _ = tx.send_blocking(UpdateMsg::Phase(UpdatePhase::Deno));
        let txp = tx.clone();
        let deno_ok =
            bigtube_core::updater::update_deno_with_progress(&deno, &mut |done, total| {
                let _ = txp.send_blocking(UpdateMsg::Progress { done, total });
            });
        let _ = tx.send_blocking(UpdateMsg::Done {
            yt_ok,
            deno_ok,
            ver,
        });
    });

    glib::spawn_future_local(async move {
        while let Ok(msg) = rx.recv().await {
            match msg {
                UpdateMsg::Phase(phase) => {
                    status.set_text(&match phase {
                        UpdatePhase::YtDlp => tr("Updating yt-dlp…"),
                        UpdatePhase::Deno => tr("Updating deno…"),
                    });
                    progress.set_fraction(0.0);
                    detail.set_text("");
                }
                UpdateMsg::Progress { done, total } => match total {
                    Some(t) if t > 0 => {
                        progress.set_fraction((done as f64 / t as f64).clamp(0.0, 1.0));
                        detail.set_text(&format!("{} / {}", human_mb(done), human_mb(t)));
                    }
                    // No Content-Length → indeterminate: pulse and show bytes so far.
                    _ => {
                        progress.pulse();
                        detail.set_text(&human_mb(done));
                    }
                },
                UpdateMsg::Done {
                    yt_ok,
                    deno_ok,
                    ver,
                } => {
                    header.set_show_end_title_buttons(true);
                    close_btn.set_visible(true);
                    // The dialog's own status/detail already reports the
                    // outcome, so no success/error toast here — only the
                    // startup "update available" toast remains.
                    if yt_ok {
                        progress.set_fraction(1.0);
                        status.set_text(&tr("Update complete ✅"));
                        detail.set_text(&format!("yt-dlp v{ver}"));
                        if let Some(row) = version_row.as_ref() {
                            row.set_subtitle(&format!("yt-dlp v{ver}"));
                        }
                    } else {
                        status.set_text(&tr("Update failed"));
                        detail.set_text(&if deno_ok {
                            tr("Deno updated, but yt-dlp failed.")
                        } else {
                            tr("Update check failed.")
                        });
                    }
                    if let Some(f) = on_finish.as_ref() {
                        f();
                    }
                }
            }
        }
    });
}

// =============================================================================
// SCHEDULED (per-row editing)
// =============================================================================

// =============================================================================
// SHARED LIST / FILE HELPERS (used by both the downloads and converter pages)
// =============================================================================

/// Scroll the `.playing`-highlighted row of a boxed-list `ListBox` into view
/// within its `ScrolledWindow`, if the current scroll position hides it. The
/// `.playing` class sits on each `ListBoxRow`'s child (the result/playlist row),
/// so we test the child, then scroll the wrapping row into the viewport.
pub(crate) fn scroll_playing_row_into_view(list: &gtk::ListBox, scrolled: &gtk::ScrolledWindow) {
    let mut child = list.first_child();
    while let Some(row_w) = child {
        child = row_w.next_sibling();
        let playing = row_w
            .downcast_ref::<gtk::ListBoxRow>()
            .and_then(|r| r.child())
            .map(|inner| inner.has_css_class("playing"))
            .unwrap_or(false);
        if !playing {
            continue;
        }
        if let Some(b) = row_w.compute_bounds(list) {
            let (top, bottom) = (b.y() as f64, (b.y() + b.height()) as f64);
            let adj = scrolled.vadjustment();
            if top < adj.value() {
                adj.set_value(top);
            } else if bottom > adj.value() + adj.page_size() {
                adj.set_value(bottom - adj.page_size());
            }
        }
        break;
    }
}

/// Remove a card from a `ListBox`. A `ListBox` wraps non-row children in an
/// auto-created `ListBoxRow`, so removing the inner card directly can fail —
/// remove the wrapper row when present.
fn remove_list_card(list: &gtk::ListBox, card: &gtk::Box) {
    if let Some(row) = card.ancestor(gtk::ListBoxRow::static_type()) {
        list.remove(&row);
    } else {
        list.remove(card);
    }
}

/// Delete a produced output file, defensively: only an existing **regular file**
/// (never a directory, never an empty path) is removed, and errors are ignored.
/// Centralizes every "delete the file too" action so none can touch a directory.
fn delete_output_file(path: &str) {
    let p = std::path::Path::new(path);
    if !path.is_empty() && p.is_file() {
        let _ = std::fs::remove_file(p);
    }
}

/// Path to the persisted search-history file.
fn search_history_path() -> std::path::PathBuf {
    bigtube_core::paths::config_dir().join("search_history.json")
}

/// Add/remove the `.playing` highlight on `container` as the player's current
/// track (its url/path) matches `path`. Uses a weak widget ref so a removed row
/// isn't kept alive.
/// Disconnects a row's `now_playing` notify handler once the row widget is
/// finalized. Stored as widget qdata so its `Drop` runs when the widget dies —
/// without it, every created row leaves a live handler on the long-lived
/// `NowPlaying` object, piling up across history reloads/clears.
struct PlayHighlightGuard {
    np: glib::WeakRef<NowPlaying>,
    ids: Vec<glib::SignalHandlerId>,
}

impl Drop for PlayHighlightGuard {
    fn drop(&mut self) {
        if let Some(np) = self.np.upgrade() {
            for id in self.ids.drain(..) {
                np.disconnect(id);
            }
        }
    }
}

const PLAY_HIGHLIGHT_GUARD: &str = "bigtube-play-highlight-guard";

/// Highlight `container` while its `path` is the active track, and mirror the
/// bar's play/pause glyph on `btn_play` (pause while playing, play otherwise) so
/// the row button stays in sync with the player.
fn wire_play_highlight(
    state: &Rc<AppState>,
    container: &gtk::Box,
    path: Rc<RefCell<String>>,
    btn_play: &gtk::Button,
) {
    let Some(player) = state.player.borrow().clone() else {
        return;
    };
    let np = player.now_playing();
    let refresh = {
        let weak = container.downgrade();
        let btn = btn_play.downgrade();
        let np = np.clone();
        let path = path.clone();
        Rc::new(move || {
            let Some(cont) = weak.upgrade() else {
                return;
            };
            let cur = np.url();
            let p = path.borrow();
            let active = !cur.is_empty() && !p.is_empty() && *p == cur;
            if active {
                cont.add_css_class("playing");
            } else {
                cont.remove_css_class("playing");
            }
            if let Some(btn) = btn.upgrade() {
                btn.set_icon_name(if active && np.playing() {
                    "bigtube-media-playback-pause-symbolic"
                } else {
                    "bigtube-media-playback-start-symbolic"
                });
            }
        })
    };
    refresh();
    let id_url = {
        let refresh = refresh.clone();
        np.connect_url_notify(move |_| refresh())
    };
    let id_playing = {
        let refresh = refresh.clone();
        np.connect_playing_notify(move |_| refresh())
    };
    let guard = PlayHighlightGuard {
        np: np.downgrade(),
        ids: vec![id_url, id_playing],
    };
    unsafe {
        container.set_data::<PlayHighlightGuard>(PLAY_HIGHLIGHT_GUARD, guard);
    }
}

fn open_containing_folder(state: &Rc<AppState>, path: &str) {
    if path.is_empty() {
        return;
    }
    let file = gtk::gio::File::for_path(path);
    let launcher = gtk::FileLauncher::new(Some(&file));
    let window = state.window.borrow().clone();
    launcher.open_containing_folder(window.as_ref(), gtk::gio::Cancellable::NONE, |_| {});
}

/// Path to the persisted converter-history file.
fn converter_history_path() -> std::path::PathBuf {
    bigtube_core::paths::config_dir().join("converter_history.json")
}

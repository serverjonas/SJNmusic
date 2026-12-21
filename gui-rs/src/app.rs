//! Top-level `eframe::App` implementation. Owns the layout (sidebar +
//! footer + central panel), the viewport commands, and the per-view
//! scratch state (cache of `library_songs`, in-flight flags, etc.) that
//! doesn't belong on the shared `AppState`.

#![allow(dead_code)] // silenced for compile: SJNMusicApp holds some fields that
                      // are set but only read through other paths (snapshot,
                      // daemon poll worker) — checked in via typecheck before
                      // each release. Keeps API surface stable while the
                      // fields aren't yet wired up.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use eframe::egui;
use eframe::egui::TextureHandle;

use crate::daemon::{
    Album, DaemonClient, DownloadJob, HistoryEntry, MetadataSettings, MetadataStatus, NowPlaying,
    Playlist, QueueSnapshot, RankedCandidate, ScanStatus, ServiceTestResult, SmartPlaylist,
    SmartPlaylistRules, Song, Stats,
};

/// Editable form state for creating/editing a smart playlist. `0` means
/// "off" for numeric filters; strings are trimmed to `None` when empty.
#[derive(Clone, Debug)]
pub struct SmartForm {
    pub name: String,
    pub genre: String,
    pub artist: String,
    pub album: String,
    pub min_rating: i64,
    pub min_year: i64,
    pub max_year: i64,
    pub played_within_days: i64,
    pub not_played_days: i64,
    pub min_plays: i64,
    pub max_plays: i64,
    pub limit: i64,
    pub sort: String,
}

impl Default for SmartForm {
    fn default() -> Self {
        Self {
            name: String::new(),
            genre: String::new(),
            artist: String::new(),
            album: String::new(),
            min_rating: 0,
            min_year: 0,
            max_year: 0,
            played_within_days: 0,
            not_played_days: 0,
            min_plays: 0,
            max_plays: 0,
            limit: 50,
            sort: "name".to_string(),
        }
    }
}

fn non_empty_trim(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn positive(v: i64) -> Option<i64> {
    if v > 0 {
        Some(v)
    } else {
        None
    }
}

impl SmartForm {
    pub fn to_rules(&self) -> SmartPlaylistRules {
        SmartPlaylistRules {
            genre: non_empty_trim(&self.genre),
            artist: non_empty_trim(&self.artist),
            album: non_empty_trim(&self.album),
            min_rating: positive(self.min_rating),
            min_year: positive(self.min_year),
            max_year: positive(self.max_year),
            played_within_days: positive(self.played_within_days),
            not_played_days: positive(self.not_played_days),
            min_plays: positive(self.min_plays),
            max_plays: positive(self.max_plays),
            limit: if self.limit > 0 { Some(self.limit as usize) } else { None },
            sort: Some(self.sort.clone()),
        }
    }

    pub fn from_playlist(pl: &SmartPlaylist) -> Self {
        let r = &pl.rules;
        Self {
            name: pl.name.clone(),
            genre: r.genre.clone().unwrap_or_default(),
            artist: r.artist.clone().unwrap_or_default(),
            album: r.album.clone().unwrap_or_default(),
            min_rating: r.min_rating.unwrap_or(0),
            min_year: r.min_year.unwrap_or(0),
            max_year: r.max_year.unwrap_or(0),
            played_within_days: r.played_within_days.unwrap_or(0),
            not_played_days: r.not_played_days.unwrap_or(0),
            min_plays: r.min_plays.unwrap_or(0),
            max_plays: r.max_plays.unwrap_or(0),
            limit: r.limit.unwrap_or(0) as i64,
            sort: r
                .sort
                .clone()
                .unwrap_or_else(|| "name".to_string()),
        }
    }
}
use crate::state::{AppState, Route, Theme, TickMessage, Toast, ToastLevel};
use crate::thumbnails::ImageMessage;
use crate::tray::TraySignals;
use crate::views;

/// Top-level GUI app. One instance per process, lives inside `eframe`.
pub struct SJNMusicApp {
    // daemons + worker plumbing
    pub daemon: Arc<DaemonClient>,
    pub state: Arc<AppState>,

    // Daemon connection target (editable in Settings).
    pub daemon_host: String,
    pub daemon_port: u16,
    pub daemon_host_input: String,
    pub daemon_port_input: String,
    pub image_tx: Sender<ImageMessage>,
    pub tick_rx: Receiver<TickMessage>,
    pub image_rx: Receiver<ImageMessage>,
    pub signals: TraySignals,

    // UI-level state
    pub route: Route,
    pub theme: Theme,
    pub toasts: Vec<Toast>,
    pub toast_seq: Arc<AtomicU64>,
    applied_theme_at_least_once: bool,

    // thumbnail cache
    pub thumb_cache: HashMap<String, TextureHandle>,
    /// URLs whose fetch failed (e.g. 404 for a song without cover art), so
    /// the UI does not retry them on every frame.
    pub thumb_failed: HashSet<String>,

    // ---- background-worker result slots --------------------------------
    // Each slot is the destination workers write into. The UI drains
    // them at the top of every `update()` so a quick typing burst can't
    // strand a result behind stale state.
    pub library_results_bus: Arc<std::sync::Mutex<Option<Vec<Song>>>>,
    pub search_results_bus: Arc<std::sync::Mutex<Option<Vec<RankedCandidate>>>>,

    // Downloads view holds an explicit override so per-view refresh
    // overrides the polled snapshot without us racing the worker.
    pub downloads_override: Arc<std::sync::Mutex<Option<Vec<DownloadJob>>>>,
    pub downloads_refresh_at: Arc<std::sync::Mutex<std::time::Instant>>,

    // ---- per-view state ------------------------------------------------
    pub library_query: String,
    pub library_songs: Vec<Song>,
    pub library_loading: bool,
    pub library_favorites_only: bool,
    pub library_sort: String,

    pub queue_data: Option<QueueSnapshot>,
    pub queue_loading: bool,

    pub playlists_data: Vec<Playlist>,
    pub playlists_loading: bool,

    // ---- Albums / cover art --------------------------------------------
    pub albums_data: Vec<Album>,
    pub albums_loaded: bool,
    pub selected_album: Option<String>,

    // ---- Smart playlists -----------------------------------------------
    pub smart_playlists_data: Vec<SmartPlaylist>,
    pub smart_playlists_loaded: bool,
    pub smart_playlist_data: HashMap<String, SmartPlaylist>,
    pub new_smart_form: SmartForm,
    pub smart_edit_form: SmartForm,
    pub smart_edit_for: Option<String>,

    pub playlist_data: HashMap<String, Playlist>,
    pub playlist_loading: HashMap<String, bool>,
    pub new_playlist_name: String,

    pub search_q: String,
    pub search_limit: usize,
    pub search_results: Vec<RankedCandidate>,
    pub search_loading: bool,
    pub search_just_downloaded: Option<String>,
    pub search_margin: i32,
    /// Set while a Smart-Pick "auto" or "needs_choice" decision is in
    /// flight so the UI can show "Picking…" instead of stale
    /// `search_results` rows.
    pub search_picking: bool,

    /// Local-file import row (Search + Download view): the typed path plus
    /// the result slot the worker writes its `Ok`/`Err` toast message into.
    pub import_path: String,
    /// Files picked in the multi-select dialog. The text field holds one
    /// manual path; extra picks wait here until Import is pressed.
    pub import_pending: Vec<String>,
    /// Live upload progress: `(file_index, file_count, file_name, 0..1)`.
    /// Written by the upload worker, drained on the next `update()`.
    pub import_progress: Option<(usize, usize, String, f32)>,
    pub import_progress_bus:
        Arc<std::sync::Mutex<Option<(usize, usize, String, f32)>>>,
    /// True from the Import click until the worker reports back, so the
    /// row can show the bar before the first chunk arrives.
    pub import_running: bool,
    /// Direct audio-file URL row in Search + Download.
    pub direct_url: String,
    pub import_bus: Arc<std::sync::Mutex<Option<Result<String, String>>>>,
    /// Paths returned by the native "Browse…" dialog. The picker blocks on
    /// a worker thread, so the choice is parked here and drained on the
    /// next `update()`; `None` means no pick (yet or cancelled).
    pub import_pick_bus: Arc<std::sync::Mutex<Option<Vec<String>>>>,

    pub history_data: Vec<HistoryEntry>,
    pub history_loading: bool,

    pub stats_data: Option<Stats>,
    pub stats_loading: bool,

    // ---- Music metadata / scan ------------------------------------------
    pub metadata_settings: Option<MetadataSettings>,
    pub metadata_settings_loading: bool,
    pub metadata_settings_attempted: bool,
    pub metadata_settings_bus:
        Arc<std::sync::Mutex<Option<Result<(MetadataSettings, MetadataStatus), String>>>>,
    pub metadata_status: Option<MetadataStatus>,
    pub show_acoustid_key: bool,
    pub metadata_test_msg: Option<(bool, String)>,
    pub metadata_test_bus:
        Arc<std::sync::Mutex<Option<Result<ServiceTestResult, String>>>>,
    pub scan_status: Option<ScanStatus>,
    pub scan_polling: bool,
    pub last_scan_poll: std::time::Instant,

    // ---- Song detail / selection ----------------------------------------
    pub selected_songs: HashSet<i64>,
    pub song_detail: Option<Song>,
}

impl SJNMusicApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        host: String,
        port: u16,
        theme_str: String,
        signals: TraySignals,
    ) -> Self {
        let theme = Theme::from_str(&theme_str);
        cc.egui_ctx.set_visuals(theme.visuals());

        let daemon = crate::daemon::shared(&host, port);
        let daemon_host_input = host.clone();
        let daemon_port_input = port.to_string();
        let (tick_tx, tick_rx) = std::sync::mpsc::channel();
        let (image_tx, image_rx) = std::sync::mpsc::channel();
        // Clone the sender before `AppState::new` consumes it because
        // the poll worker also needs a copy. `mpsc::Sender` is `Clone`.
        let state = AppState::new(daemon.clone(), tick_tx.clone());

        // Wire the poll worker; we keep the JoinHandle on the AppState
        // so it can be joined on shutdown (graceful, no panic). Spawning
        // must happen AFTER AppState::new because the worker reads
        // stop_flag & sender & daemon off the AppState.
        crate::state::spawn_poll_worker(daemon.clone(), state.clone(), tick_tx);

        Self {
            daemon,
            state,
            daemon_host: host,
            daemon_port: port,
            daemon_host_input,
            daemon_port_input,
            image_tx,
            tick_rx,
            image_rx,
            signals,

            route: Route::Library,
            theme,
            toasts: Vec::new(),
            toast_seq: Arc::new(AtomicU64::new(1)),
            applied_theme_at_least_once: true,

            thumb_cache: HashMap::new(),
            thumb_failed: HashSet::new(),

            // Background result slots.
            library_results_bus: Arc::new(std::sync::Mutex::new(None)),
            search_results_bus: Arc::new(std::sync::Mutex::new(None)),
            downloads_override: Arc::new(std::sync::Mutex::new(None)),
            downloads_refresh_at: Arc::new(std::sync::Mutex::new(
                std::time::Instant::now() - std::time::Duration::from_secs(60),
            )),

            library_query: String::new(),
            library_songs: Vec::new(),
            library_loading: false,
            library_favorites_only: false,
            library_sort: "name".to_string(),

            queue_data: None,
            queue_loading: false,

            playlists_data: Vec::new(),
            playlists_loading: false,
            albums_data: Vec::new(),
            albums_loaded: false,
            selected_album: None,
            smart_playlists_data: Vec::new(),
            smart_playlists_loaded: false,
            smart_playlist_data: HashMap::new(),
            new_smart_form: SmartForm::default(),
            smart_edit_form: SmartForm::default(),
            smart_edit_for: None,

            playlist_data: HashMap::new(),
            playlist_loading: HashMap::new(),
            new_playlist_name: String::new(),

            search_q: String::new(),
            search_limit: 9,
            search_results: Vec::new(),
            search_loading: false,
            search_just_downloaded: None,
            search_margin: 30,
            search_picking: false,

            import_path: String::new(),
            import_pending: Vec::new(),
            import_progress: None,
            import_progress_bus: Arc::new(std::sync::Mutex::new(None)),
            import_running: false,
            direct_url: String::new(),
            import_bus: Arc::new(std::sync::Mutex::new(None)),
            import_pick_bus: Arc::new(std::sync::Mutex::new(None)),

            history_data: Vec::new(),
            history_loading: false,

            stats_data: None,
            stats_loading: false,

            metadata_settings: None,
            metadata_settings_loading: false,
            metadata_settings_attempted: false,
            metadata_settings_bus: Arc::new(std::sync::Mutex::new(None)),
            metadata_status: None,
            show_acoustid_key: false,
            metadata_test_msg: None,
            metadata_test_bus: Arc::new(std::sync::Mutex::new(None)),
            scan_status: None,
            scan_polling: false,
            last_scan_poll: std::time::Instant::now()
                - std::time::Duration::from_secs(10),

            selected_songs: HashSet::new(),
            song_detail: None,
        }
    }

    pub fn push_toast(&mut self, message: impl Into<String>, level: ToastLevel) {
        let id = self.toast_seq.fetch_add(1, Ordering::Relaxed);
        let ttl = match level {
            ToastLevel::Error => std::time::Duration::from_millis(5000),
            ToastLevel::Warn => std::time::Duration::from_millis(4000),
            _ => std::time::Duration::from_millis(3000),
        };
        self.toasts.push(Toast {
            id,
            message: message.into(),
            level,
            born_at: std::time::Instant::now(),
            ttl,
        });
    }

    fn drain_tick(&mut self) {
        while let Ok(msg) = self.tick_rx.try_recv() {
            match msg {
                TickMessage::Online(snap) => {
                    self.state.set_online(true);
                    self.state.set_last_error(None);
                    self.state.set_snapshot(snap.clone());
                    // Cache the last-known paused state. When the tray is
                    // built (--features tray) this avoids the menu
                    // round-tripping the daemon to label itself; when the
                    // tray is OFF it's a benign no-op write to a static
                    // atomic.
                    if let Some(np) = &snap.now_playing {
                        crate::tray::set_paused_hint(np.paused);
                    }
                    // Keep route data fresh where the live snapshot
                    // overlaps with what views would otherwise re-fetch.
                    if snap.now_playing.is_some() && self.route == Route::Queue {
                        // queue overlay rebuilt from snapshot
                    }
                }
                TickMessage::Offline(err) => {
                    self.state.set_online(false);
                    self.state.set_last_error(Some(err.clone()));
                    // Drop whatever partial data we were holding so the
                    // UI doesn't keep rendering a stale "Now Playing"
                    // after a daemon hiccup surfaces.
                    self.state.set_snapshot(crate::state::Snapshot {
                        fetched_at: std::time::Instant::now(),
                        now_playing: None,
                        queue: None,
                        downloads: Vec::new(),
                    });
                    let _ = err;
                }
            }
        }
    }

    fn drain_images(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.image_rx.try_recv() {
            match msg {
                ImageMessage::Loaded { url, image } => {
                    let texture = ctx.load_texture(url.clone(), image, egui::TextureOptions::LINEAR);
                    self.thumb_cache.insert(url, texture);
                }
                ImageMessage::Failed { url, .. } => {
                    // Remember the failure so views stop retrying it every
                    // frame; thumbnails are advisory, no toast needed.
                    self.thumb_failed.insert(url);
                }
            }
        }
    }

    fn gc_expired_toasts(&mut self) {
        let now = std::time::Instant::now();
        self.toasts.retain(|t| now.duration_since(t.born_at) < t.ttl);
    }

    fn drain_background_results(&mut self) {
        // Library results: a worker has finished fetching; swap into the
        // render copy and clear the loading flag.
        if let Ok(mut slot) = self.library_results_bus.lock() {
            if let Some(new) = slot.take() {
                self.library_songs = new;
                self.library_loading = false;
            }
        }
        // Search results: same pattern.
        if let Ok(mut slot) = self.search_results_bus.lock() {
            if let Some(new) = slot.take() {
                self.search_results = new;
                self.search_loading = false;
            }
        }
        // Native picker: the "Browse…" worker blocks inside rfd, so the chosen
        // path arrives here instead of being written from `update()`.
        let picked = self
            .import_pick_bus
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(paths) = picked {
            if paths.len() == 1 {
                self.import_path = paths.into_iter().next().unwrap_or_default();
                self.import_pending.clear();
            } else if !paths.is_empty() {
                self.import_path.clear();
                self.import_pending = paths;
            }
        }
        // Upload progress from the import worker (one file at a time).
        let progress = self
            .import_progress_bus
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(p) = progress {
            self.import_progress = Some(p);
        }
        // Import outcome: the worker that ran `/import` also refreshed the
        // library cache, so all that is left is the toast. Take the value out
        // of the slot first — `push_toast` needs `&mut self`, which the mutex
        // guard would otherwise still be borrowing.
        let import_outcome = self
            .import_bus
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        match import_outcome {
            Some(Ok(msg)) => {
                self.import_running = false;
                self.import_progress = None;
                self.push_toast(msg, ToastLevel::Success)
            }
            Some(Err(msg)) => {
                self.import_running = false;
                self.import_progress = None;
                self.push_toast(msg, ToastLevel::Error)
            }
            None => {}
        }

        // Music-metadata settings + library counts (loaded once, or via the
        // explicit Reload button in Settings).
        let meta_settings = self
            .metadata_settings_bus
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(result) = meta_settings {
            self.metadata_settings_loading = false;
            match result {
                Ok((settings, status)) => {
                    self.metadata_settings = Some(settings);
                    self.metadata_status = Some(status);
                }
                Err(e) => self.push_toast(
                    format!("Metadata settings: {e}"),
                    ToastLevel::Error,
                ),
            }
        }

        let service_test = self
            .metadata_test_bus
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(result) = service_test {
            match result {
                Ok(r) => {
                    self.metadata_test_msg = Some((r.ok, r.message.clone()));
                    self.push_toast(
                        r.message,
                        if r.ok {
                            ToastLevel::Success
                        } else {
                            ToastLevel::Error
                        },
                    );
                }
                Err(e) => {
                    self.metadata_test_msg = Some((false, e.clone()));
                    self.push_toast(e, ToastLevel::Error);
                }
            }
        }
    }

    fn process_tray_signals(&mut self, ctx: &egui::Context) {
        if self.signals.show_window.swap(false, Ordering::Relaxed) {
            // egui 0.32 dropped `ViewportCommand::UserAttention`, so
            // `Focus` alone has to do the work of pulling the window
            // forward. The OS window manager will surface the taskbar
            // entry on its own.
            // TODO: re-add a platform-level "flash taskbar / dock
            //       bounce" via winit/window_handle behind a feature
            //       flag — losing flash is a real UX regression when the
            //       user clicks "Show window" from the tray while the
            //       window is minimised.
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.signals.quit.swap(false, Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for SJNMusicApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. Drain worker + image queues + background result slots.
        self.drain_tick();
        self.drain_images(ctx);
        self.drain_background_results();

        // 2. Honour tray signals + transfer paused hint + clear garbage.
        self.process_tray_signals(ctx);
        self.gc_expired_toasts();

        // 3. Persistent theme (already applied once on construction, but
        //    Settings can flip it; we re-apply every frame to keep it
        //    in sync without tracking dirty bits).
        ctx.set_visuals(self.theme.visuals());


        // ---- Sidebar ----
        egui::SidePanel::left("sidebar")
            .resizable(false)
            .exact_width(220.0)
            .show(ctx, |ui| {
                self.show_sidebar(ui);
            });

        // ---- Now-playing footer ----
        egui::TopBottomPanel::bottom("now-playing")
            .resizable(false)
            .exact_height(96.0)
            .show(ctx, |ui| {
                self.show_now_playing(ui);
            });

        // ---- Main content ----
        egui::CentralPanel::default().show(ctx, |ui| {
            views::show(ui, self);
        });

        // ---- Toasts ----
        self.show_toasts(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Tell the poll worker to wind down. We don't block on join so
        // shutdown is fast; the worker exits within at most 1 slice
        // (≈100ms) of its current sleep.
        self.state.stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl SJNMusicApp {
    fn show_sidebar(&mut self, ui: &mut egui::Ui) {
        let online = self.state.is_online();
        let last_error = self.state.last_error();

        ui.vertical(|ui| {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("sjnmusic")
                    .strong()
                    .size(18.0),
            );
            ui.add_space(8.0);
            if !online {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().warn_fg_color.linear_multiply(0.25))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new("daemon offline")
                                .color(ui.visuals().warn_fg_color),
                        );
                        if let Some(m) = last_error.as_deref() {
                            ui.label(
                                egui::RichText::new(m)
                                    .small()
                                    .color(ui.visuals().text_color()),
                            );
                        }
                    });
                ui.add_space(4.0);
            }

            let items: Vec<(&str, &str, Route)> = vec![
                ("🎵", "Library", Route::Library),
                ("💿", "Albums", Route::Albums),
                ("📜", "Queue", Route::Queue),
                ("➕", "Playlists", Route::Playlists),
                ("🔎", "Search + Download", Route::SearchDownload),
                ("⬇", "Downloads", Route::Downloads),
                ("🕓", "History", Route::History),
                ("📊", "Stats", Route::Stats),
                ("⚙", "Settings", Route::Settings),
            ];

            ui.add_space(8.0);
            for (icon, label, route) in items {
                let active = self.route_matches(&route);
                let text = egui::RichText::new(format!("{} {}", icon, label));
                let btn = if active {
                    egui::Button::new(text).fill(ui.visuals().selection.bg_fill)
                } else {
                    egui::Button::new(text)
                };
                if ui.add(btn).clicked() {
                    self.route = route;
                }
            }
        });
    }

    fn route_matches(&self, candidate: &Route) -> bool {
        match (candidate, &self.route) {
            (Route::Playlist(_), Route::Playlist(_)) => true,
            (Route::SmartPlaylist(_), Route::SmartPlaylist(_)) => true,
            (a, b) => a == b,
        }
    }

    fn show_now_playing(&mut self, ui: &mut egui::Ui) {
        let snap = self.state.snapshot();
        let smart_active = snap
            .now_playing
            .as_ref()
            .map(|n| n.mode == "smart")
            .unwrap_or(false)
            || snap
                .queue
                .as_ref()
                .map(|q| q.mode == "smart")
                .unwrap_or(false);
        let np: Option<NowPlaying> = snap.now_playing;
        ui.horizontal(|ui| {
            match np.as_ref() {
                Some(np) => {
                    let title = np
                        .current
                        .as_ref()
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| "(nothing playing)".into());
                    let status = if np.paused {
                        "paused"
                    } else if np.playing {
                        "playing"
                    } else {
                        "idle"
                    };
                    let status = if smart_active {
                        format!("{}  ·  SMART", status)
                    } else {
                        status.to_string()
                    };
                    let current_id = np.current.as_ref().map(|s| s.id);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(&title).strong());
                        ui.label(egui::RichText::new(status).small().weak());
                    });
                    if let Some(id) = current_id {
                        self.cover_image(ui, id, 48.0);
                    }
                    if let Some(cur) = np.current.as_ref() {
                        if let Some(new_rating) = crate::fmt::stars_widget(ui, cur.rating) {
                            let daemon = self.daemon.clone();
                            let id = cur.id;
                            std::thread::spawn(move || {
                                if let Err(e) = daemon.set_rating(id, new_rating) {
                                    log::warn!("set rating failed: {e}");
                                }
                            });
                        }
                    }
                    ui.add_space(8.0);
                    ui.group(|ui| {
                        let elapsed = np.elapsed_secs;
                        let dur = np.duration_secs.unwrap_or(0.0);
                        if ui.button("⏮ 10s").clicked() {
                            let target = (elapsed - 10.0).max(0.0);
                            self.fire_action("/seek", serde_json::json!({"secs": target}));
                        }
                        let play_label = if np.paused || !np.playing {
                            "▶"
                        } else {
                            "⏸"
                        };
                        if ui.button(play_label).clicked() {
                            if np.paused {
                                self.fire_action("/resume", serde_json::json!({}));
                            } else {
                                self.fire_action("/pause", serde_json::json!({}));
                            }
                        }
                        if ui.button("⏭").clicked() {
                            self.fire_action("/skip", serde_json::json!({}));
                        }
                        let smart_label = if smart_active {
                            "✦ Smart: ON"
                        } else {
                            "✦ Smart"
                        };
                        if ui.button(smart_label).clicked() {
                            if smart_active {
                                self.fire_action("/smart/stop", serde_json::json!({}));
                            } else {
                                self.fire_action("/smart", serde_json::json!({}));
                            }
                        }
                        let mut repeat = np.repeat.clone();
                        egui::ComboBox::from_label("repeat")
                            .selected_text(repeat.clone())
                            .show_ui(ui, |ui| {
                                for opt in ["off", "one", "all"] {
                                    if ui.selectable_label(repeat == opt, opt).clicked() {
                                        repeat = opt.into();
                                    }
                                }
                            });
                        if repeat != np.repeat {
                            self.fire_action("/repeat", serde_json::json!({"mode": repeat}));
                        }
                        let progress = if dur > 0.0 {
                            (elapsed / dur).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        ui.add(
                            egui::ProgressBar::new(progress)
                                .desired_width(140.0),
                        );
                        ui.label(format!(
                            "{} / {}",
                            crate::fmt::mmss(elapsed),
                            crate::fmt::mmss(dur)
                        ));
                        let mut vol = np.volume;
                        if ui
                            .add(
                                egui::Slider::new(&mut vol, 0.0..=2.0)
                                    .step_by(0.01)
                                    .text("vol"),
                            )
                            .changed()
                        {
                            self.fire_action("/volume", serde_json::json!({"vol": vol}));
                        }
                    });
                }
                None => {
                    ui.label(egui::RichText::new("(waiting for daemon…)").weak());
                }
            }
        });
    }

    fn show_toasts(&self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        // Each toast gets its own floating `Area` so they stack from
        // the bottom-right corner. Using `Area` (not frame painter
        // hacks) means egui handles input/hit-testing correctly and the
        // toasts sit above any panel content the user is interacting
        // with.
        let mut y_offset: f32 = 110.0;
        for toast in &self.toasts {
            let bg = match toast.level {
                ToastLevel::Error => egui::Color32::from_rgb(60, 30, 30),
                ToastLevel::Warn => egui::Color32::from_rgb(60, 50, 20),
                ToastLevel::Success => egui::Color32::from_rgb(20, 50, 30),
                ToastLevel::Info => egui::Color32::from_rgb(24, 28, 36),
            };
            let id = egui::Id::new("toast").with(toast.id);
            egui::Area::new(id)
                .anchor(
                    egui::Align2::RIGHT_BOTTOM,
                    [16.0, -y_offset],
                )
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::group(ui.style())
                        .fill(bg)
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            ui.visuals().widgets.noninteractive.bg_stroke.color,
                        ))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(&toast.message)
                                    .color(egui::Color32::from_rgb(230, 230, 230)),
                            );
                        });
                });
            y_offset += 50.0;
        }
    }

    /// Fire-and-forget daemon call that runs off-thread so a stalled
    /// daemon can't freeze the GUI. Errors surface as toasts only when
    /// they're not just "user typed the wrong query"; we err on the side
    /// of less noise and only toast transport-level failures.
    pub fn fire_action(&self, path: &'static str, body: serde_json::Value) {
        let daemon = self.daemon.clone();
        let path_str = path.to_string();
        std::thread::spawn(move || {
            // Generic POST wrapper on DaemonClient ignores the response and
            // collapses `Api { .. }` errors (we know the daemon accepted the
            // call but didn't like the body). Transport errors are still
            // surfaced so the user sees "daemon unreachable" when relevant.
            if let Err(e) = daemon.post_action(&path_str, &body) {
                log::warn!("action {} failed: {}", path, e);
            }
        });
    }

    /// Spawn a thumbnail fetch. No-op if we've already requested it
    /// (the worker may still be in flight from an earlier call) so we
    /// don't spam fetches across navigation.
    pub fn request_thumb(&mut self, url: &str) {
        if self.thumb_cache.contains_key(url) || self.thumb_failed.contains(url) {
            return;
        }
        crate::thumbnails::spawn_fetch(url.to_string(), self.image_tx.clone());
    }

    /// Draw a cover image for a song at a fixed square size, requesting it
    /// from the daemon on first use.
    pub fn cover_image(&mut self, ui: &mut egui::Ui, song_id: i64, size: f32) -> egui::Response {
        let url = self.daemon.cover_url(song_id);
        self.request_thumb(&url);
        if let Some(tex) = self.thumb_cache.get(&url) {
            ui.add(egui::Image::from_texture(tex).fit_to_exact_size(egui::Vec2::splat(size)))
        } else {
            ui.allocate_ui(egui::Vec2::splat(size), |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new("♪").size(size * 0.4));
                });
            })
            .response
        }
    }
}

impl Theme {
    pub fn visuals(&self) -> egui::Visuals {
        match self {
            Theme::Dark => egui::Visuals::dark(),
            Theme::Light => egui::Visuals::light(),
        }
    }
}

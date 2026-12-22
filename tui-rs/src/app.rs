//! Application state, background loading/polling and keyboard handling.
//!
//! Keys: Tab / Shift+Tab switch views, Up/Down (j/k) move the selection,
//! Enter confirms, `/` starts a search/filter, Esc cancels, `q` quits.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::daemon::{
    DaemonClient, DaemonError, DownloadJob, HistoryEntry, NowPlaying, Playlist, QueueSnapshot,
    RankedCandidate, Song, Stats,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Library,
    Queue,
    Playlists,
    Search,
    Downloads,
    History,
    Stats,
    Settings,
}

impl View {
    pub const ALL: [View; 8] = [
        View::Library,
        View::Queue,
        View::Playlists,
        View::Search,
        View::Downloads,
        View::History,
        View::Stats,
        View::Settings,
    ];

    pub fn title(self) -> &'static str {
        match self {
            View::Library => "Library",
            View::Queue => "Queue",
            View::Playlists => "Playlists",
            View::Search => "Search + Download",
            View::Downloads => "Downloads",
            View::History => "History",
            View::Stats => "Stats",
            View::Settings => "Settings",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|v| *v == self).unwrap_or(0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Error,
}

pub struct Status {
    pub text: String,
    pub kind: StatusKind,
    pub at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Filter,
    YtQuery,
    Host,
    Port,
}

pub struct Input {
    pub kind: InputKind,
    pub text: String,
    /// Previous value, restored when Esc cancels a filter.
    pub orig: String,
}

/// State shared with the background poll worker.
#[derive(Default)]
pub struct Snapshot {
    pub now: Option<NowPlaying>,
    pub queue: Option<QueueSnapshot>,
    pub downloads: Vec<DownloadJob>,
    pub error: Option<String>,
}

enum Msg {
    Songs(Result<Vec<Song>, String>),
    Playlists(Result<Vec<Playlist>, String>),
    History(Result<Vec<HistoryEntry>, String>),
    Stats(Result<Stats, String>),
    Yt(Result<Vec<RankedCandidate>, String>),
    Action(Result<String, String>),
}

pub struct App {
    pub client: DaemonClient,
    pub host: String,
    pub port: u16,
    pub snapshot: Arc<Mutex<Snapshot>>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,

    pub view: View,
    pub sels: [usize; 8],
    pub filters: [String; 8],

    pub songs: Vec<Song>,
    pub lib_loading: bool,
    pub lib_loaded: bool,

    pub playlists: Vec<Playlist>,
    pub pl_loading: bool,
    pub pl_loaded: bool,

    pub yt_query: String,
    pub yt_results: Vec<RankedCandidate>,
    pub yt_loading: bool,
    pub yt_searched: bool,

    pub history: Vec<HistoryEntry>,
    pub hist_loading: bool,
    pub hist_loaded: bool,

    pub stats: Option<Stats>,
    pub stats_loading: bool,

    pub input: Option<Input>,
    pub status: Option<Status>,
    /// Last volume sent, so quick repeated `+`/`-` presses stack before the
    /// once-per-second snapshot catches up.
    vol_sent: Option<(f32, Instant)>,
}

impl App {
    pub fn new(
        client: DaemonClient,
        host: String,
        port: u16,
        snapshot: Arc<Mutex<Snapshot>>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            client,
            host,
            port,
            snapshot,
            tx,
            rx,
            view: View::Library,
            sels: [0; 8],
            filters: std::array::from_fn(|_| String::new()),
            songs: Vec::new(),
            lib_loading: false,
            lib_loaded: false,
            playlists: Vec::new(),
            pl_loading: false,
            pl_loaded: false,
            yt_query: String::new(),
            yt_results: Vec::new(),
            yt_loading: false,
            yt_searched: false,
            history: Vec::new(),
            hist_loading: false,
            hist_loaded: false,
            stats: None,
            stats_loading: false,
            input: None,
            status: None,
            vol_sent: None,
        }
    }

    // ------------------------------------------------------ snapshot access

    pub fn now_snapshot(&self) -> Option<NowPlaying> {
        self.snapshot.lock().unwrap().now.clone()
    }

    pub fn queue_snapshot(&self) -> Option<QueueSnapshot> {
        self.snapshot.lock().unwrap().queue.clone()
    }

    pub fn downloads_snapshot(&self) -> Vec<DownloadJob> {
        self.snapshot.lock().unwrap().downloads.clone()
    }

    // ------------------------------------------------------ filtered views

    pub fn song_indices(&self) -> Vec<usize> {
        let f = self.filters[View::Library.index()].to_lowercase();
        self.songs
            .iter()
            .enumerate()
            .filter(|(_, s)| song_matches(s, &f))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn playlist_indices(&self) -> Vec<usize> {
        let f = self.filters[View::Playlists.index()].to_lowercase();
        self.playlists
            .iter()
            .enumerate()
            .filter(|(_, p)| f.is_empty() || contains(&p.name, &f))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn history_indices(&self) -> Vec<usize> {
        let f = self.filters[View::History.index()].to_lowercase();
        self.history
            .iter()
            .enumerate()
            .filter(|(_, h)| {
                f.is_empty() || contains(h.song_name.as_deref().unwrap_or(""), &f)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn download_indices(&self, downloads: &[DownloadJob]) -> Vec<usize> {
        let f = self.filters[View::Downloads.index()].to_lowercase();
        downloads
            .iter()
            .enumerate()
            .filter(|(_, j)| {
                f.is_empty()
                    || contains(&j.name, &f)
                    || contains(&j.status, &f)
                    || j.source.as_deref().is_some_and(|s| contains(s, &f))
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn sel(&self) -> usize {
        self.sels[self.view.index()]
    }

    fn visible_len(&self) -> usize {
        match self.view {
            View::Library => self.song_indices().len(),
            View::Queue => self
                .queue_snapshot()
                .map(|q| q.queue.len())
                .unwrap_or(0),
            View::Playlists => self.playlist_indices().len(),
            View::Search => self.yt_results.len(),
            View::Downloads => {
                let dl = self.downloads_snapshot();
                self.download_indices(&dl).len()
            }
            View::History => self.history_indices().len(),
            View::Stats => self
                .stats
                .as_ref()
                .map(|s| s.top_songs.len())
                .unwrap_or(0),
            View::Settings => 2,
        }
    }

    fn clamp_selection(&mut self) {
        let len = self.visible_len();
        let i = self.view.index();
        if len == 0 {
            self.sels[i] = 0;
        } else if self.sels[i] >= len {
            self.sels[i] = len - 1;
        }
    }

    fn move_sel(&mut self, delta: i32) {
        let len = self.visible_len();
        let i = self.view.index();
        if len == 0 {
            self.sels[i] = 0;
            return;
        }
        let cur = self.sels[i].min(len - 1) as i32;
        let next = (cur + delta).clamp(0, len as i32 - 1);
        self.sels[i] = next as usize;
    }

    // ------------------------------------------------------------ loading

    pub fn enter_view(&mut self) {
        match self.view {
            View::Library => self.load_library(),
            View::Playlists => self.load_playlists(),
            View::History => self.load_history(),
            View::Stats => self.load_stats(),
            _ => {}
        }
    }

    pub fn reload_current(&mut self) {
        match self.view {
            View::Library => {
                self.lib_loaded = false;
                self.load_library();
            }
            View::Playlists => {
                self.pl_loaded = false;
                self.load_playlists();
            }
            View::History => {
                self.hist_loaded = false;
                self.load_history();
            }
            View::Stats => {
                self.stats = None;
                self.load_stats();
            }
            View::Search => {
                if !self.yt_query.trim().is_empty() {
                    self.run_search();
                }
            }
            _ => {}
        }
    }

    fn spawn<F>(&self, f: F)
    where
        F: FnOnce(DaemonClient) -> Msg + Send + 'static,
    {
        let client = self.client.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(f(client));
        });
    }

    fn load_library(&mut self) {
        if self.lib_loading {
            return;
        }
        self.lib_loading = true;
        self.spawn(|c| Msg::Songs(c.songs().map_err(|e| e.to_string())));
    }

    fn load_playlists(&mut self) {
        if self.pl_loading {
            return;
        }
        self.pl_loading = true;
        self.spawn(|c| Msg::Playlists(c.playlists().map_err(|e| e.to_string())));
    }

    fn load_history(&mut self) {
        if self.hist_loading {
            return;
        }
        self.hist_loading = true;
        self.spawn(|c| Msg::History(c.history(100).map_err(|e| e.to_string())));
    }

    fn load_stats(&mut self) {
        if self.stats_loading {
            return;
        }
        self.stats_loading = true;
        self.spawn(|c| Msg::Stats(c.stats().map_err(|e| e.to_string())));
    }

    fn run_search(&mut self) {
        let q = self.yt_query.trim().to_string();
        if q.is_empty() {
            self.set_status("Type a query first: press / and Enter", StatusKind::Info);
            return;
        }
        if self.yt_loading {
            return;
        }
        self.yt_loading = true;
        self.yt_searched = true;
        self.sels[View::Search.index()] = 0;
        self.spawn(move |c| {
            Msg::Yt(c.search_yt_ranked(&q, 10).map_err(|e| e.to_string()))
        });
    }

    pub fn set_status(&mut self, text: impl Into<String>, kind: StatusKind) {
        self.status = Some(Status {
            text: text.into(),
            kind,
            at: Instant::now(),
        });
    }

    pub fn drain_msgs(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(msg) => self.handle_msg(msg),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        if let Some(st) = &self.status {
            if st.at.elapsed() > Duration::from_secs(6) {
                self.status = None;
            }
        }
        self.clamp_selection();
    }

    fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Songs(r) => {
                self.lib_loading = false;
                match r {
                    Ok(v) => {
                        self.songs = v;
                        self.lib_loaded = true;
                    }
                    Err(e) => self.set_status(format!("Library: {e}"), StatusKind::Error),
                }
            }
            Msg::Playlists(r) => {
                self.pl_loading = false;
                match r {
                    Ok(v) => {
                        self.playlists = v;
                        self.pl_loaded = true;
                    }
                    Err(e) => self.set_status(format!("Playlists: {e}"), StatusKind::Error),
                }
            }
            Msg::History(r) => {
                self.hist_loading = false;
                match r {
                    Ok(v) => {
                        self.history = v;
                        self.hist_loaded = true;
                    }
                    Err(e) => self.set_status(format!("History: {e}"), StatusKind::Error),
                }
            }
            Msg::Stats(r) => {
                self.stats_loading = false;
                match r {
                    Ok(v) => self.stats = Some(v),
                    Err(e) => self.set_status(format!("Stats: {e}"), StatusKind::Error),
                }
            }
            Msg::Yt(r) => {
                self.yt_loading = false;
                match r {
                    Ok(v) => {
                        if v.is_empty() {
                            self.yt_results.clear();
                            self.set_status("No yt-dlp results", StatusKind::Info);
                        } else {
                            self.yt_results = v;
                        }
                    }
                    Err(e) => self.set_status(format!("Search: {e}"), StatusKind::Error),
                }
            }
            Msg::Action(r) => match r {
                Ok(m) => self.set_status(m, StatusKind::Info),
                Err(e) => self.set_status(e, StatusKind::Error),
            },
        }
    }

    // ----------------------------------------------------------- actions

    fn run_action<F>(&mut self, ok: String, f: F)
    where
        F: FnOnce(&DaemonClient) -> Result<(), DaemonError> + Send + 'static,
    {
        self.set_status(ok.clone(), StatusKind::Info);
        let client = self.client.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let res = f(&client).map(|_| ok).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Action(res));
        });
    }

    fn play_song(&mut self, name: &str) {
        let q = name.to_string();
        self.run_action(format!("Playing: {}", name), move |c| {
            c.play(&q).map(|_| ())
        });
    }

    fn toggle_pause(&mut self) {
        let paused = self.now_snapshot().map(|n| n.paused).unwrap_or(false);
        if paused {
            self.run_action("Resumed".to_string(), |c| c.resume().map(|_| ()));
        } else {
            self.run_action("Paused".to_string(), |c| c.pause().map(|_| ()));
        }
    }

    fn action_skip(&mut self) {
        self.run_action("Skipped".to_string(), |c| c.skip().map(|_| ()));
    }

    fn adjust_volume(&mut self, delta: f32) {
        let Some(np) = self.now_snapshot() else {
            self.set_status("Volume: daemon not reachable", StatusKind::Error);
            return;
        };
        let base = match self.vol_sent {
            Some((v, at)) if at.elapsed() < Duration::from_secs(3) => v,
            _ => np.volume,
        };
        let new_vol = (base + delta).clamp(0.0, 2.0);
        self.vol_sent = Some((new_vol, Instant::now()));
        self.run_action(format!("Volume: {:.0}%", new_vol * 100.0), move |c| {
            c.set_volume(new_vol).map(|_| ())
        });
    }

    // ----------------------------------------------------------- keyboard

    /// Handle one key press. Returns `true` when the app should quit.
    pub fn on_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('c')
        {
            return true;
        }

        // Input mode: typing into a filter / search / setting field.
        if self.input.is_some() {
            match key.code {
                KeyCode::Enter => {
                    let input = self.input.take().unwrap();
                    self.commit_input(input);
                }
                KeyCode::Esc => {
                    let input = self.input.take().unwrap();
                    if input.kind == InputKind::Filter {
                        self.filters[self.view.index()] = input.orig;
                        self.clamp_selection();
                    }
                }
                KeyCode::Backspace | KeyCode::Char(_) => {
                    let (kind, text) = {
                        let input = self.input.as_mut().unwrap();
                        match key.code {
                            KeyCode::Backspace => {
                                input.text.pop();
                            }
                            KeyCode::Char(c) => input.text.push(c),
                            _ => {}
                        }
                        (input.kind, input.text.clone())
                    };
                    if kind == InputKind::Filter {
                        self.filters[self.view.index()] = text;
                        self.clamp_selection();
                    }
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Tab => self.next_view(1),
            KeyCode::BackTab => self.next_view(-1),
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1),
            KeyCode::Char('/') => self.start_filter_or_search(),
            KeyCode::Enter => self.confirm(),
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Char('n') => self.action_skip(),
            KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_volume(0.02),
            KeyCode::Char('-') => self.adjust_volume(-0.02),
            KeyCode::Char('r') => self.reload_current(),
            KeyCode::Char('d') if self.view == View::Queue => self.queue_remove_sel(),
            KeyCode::Char('s') if self.view == View::Queue => {
                self.run_action("Queue shuffled".to_string(), |c| c.shuffle().map(|_| ()));
            }
            KeyCode::Char('c') if self.view == View::Queue => {
                self.run_action("Queue cleared".to_string(), |c| c.clear().map(|_| ()));
            }
            KeyCode::Char('a') if self.view == View::Library => self.queue_add_sel(),
            KeyCode::Esc => {
                let i = self.view.index();
                if !self.filters[i].is_empty() {
                    self.filters[i].clear();
                    self.clamp_selection();
                }
            }
            _ => {}
        }
        false
    }

    fn next_view(&mut self, delta: i32) {
        self.input = None;
        let n = View::ALL.len() as i32;
        let next = (self.view.index() as i32 + delta).rem_euclid(n) as usize;
        self.view = View::ALL[next];
        self.clamp_selection();
        self.enter_view();
    }

    fn start_filter_or_search(&mut self) {
        let kind = match self.view {
            View::Library | View::Playlists | View::History | View::Downloads => {
                InputKind::Filter
            }
            View::Search => InputKind::YtQuery,
            _ => {
                self.set_status(
                    "Search is not available in this view",
                    StatusKind::Info,
                );
                return;
            }
        };
        let orig = match kind {
            InputKind::Filter => self.filters[self.view.index()].clone(),
            _ => String::new(),
        };
        let text = match kind {
            InputKind::Filter => orig.clone(),
            _ => String::new(),
        };
        self.input = Some(Input { kind, text, orig });
    }

    fn commit_input(&mut self, input: Input) {
        match input.kind {
            InputKind::Filter => {
                // Filter is already applied while typing.
                self.clamp_selection();
            }
            InputKind::YtQuery => {
                self.yt_query = input.text.trim().to_string();
                self.yt_results.clear();
                self.yt_searched = false;
                if !self.yt_query.is_empty() {
                    self.run_search();
                }
            }
            InputKind::Host => {
                let host = input.text.trim().to_string();
                if host.is_empty() {
                    self.set_status("Host must not be empty", StatusKind::Error);
                    return;
                }
                self.host = host;
                self.apply_endpoint();
            }
            InputKind::Port => match input.text.trim().parse::<u16>() {
                Ok(port) => {
                    self.port = port;
                    self.apply_endpoint();
                }
                Err(_) => self.set_status("Invalid port", StatusKind::Error),
            },
        }
    }

    fn apply_endpoint(&mut self) {
        self.client.set_endpoint(&self.host, self.port);
        self.save_settings();
        self.songs.clear();
        self.lib_loaded = false;
        self.playlists.clear();
        self.pl_loaded = false;
        self.history.clear();
        self.hist_loaded = false;
        self.stats = None;
        self.yt_results.clear();
        self.yt_searched = false;
        self.enter_view();
        self.set_status(
            format!("Endpoint: {}", self.client.base()),
            StatusKind::Info,
        );
    }

    fn confirm(&mut self) {
        match self.view {
            View::Library => {
                let chosen = {
                    let idxs = self.song_indices();
                    idxs.get(self.sel())
                        .and_then(|i| self.songs.get(*i))
                        .map(|s| s.name.clone())
                };
                if let Some(name) = chosen {
                    self.play_song(&name);
                }
            }
            View::Queue => {
                let pos = (self.sel() + 1) as i64;
                let len = self
                    .queue_snapshot()
                    .map(|q| q.queue.len())
                    .unwrap_or(0);
                if (pos as usize) <= len {
                    self.run_action(format!("Jump to #{}", pos), move |c| {
                        c.queue_jump(pos).map(|_| ())
                    });
                }
            }
            View::Playlists => {
                let chosen = {
                    let idxs = self.playlist_indices();
                    idxs.get(self.sel())
                        .and_then(|i| self.playlists.get(*i))
                        .map(|p| p.name.clone())
                };
                if let Some(name) = chosen {
                    self.run_action(format!("Playing playlist \"{}\"", name), move |c| {
                        c.play_playlist(&name).map(|_| ())
                    });
                }
            }
            View::Search => {
                if self.yt_results.is_empty() {
                    if self.yt_query.trim().is_empty() {
                        self.start_filter_or_search();
                    } else {
                        self.run_search();
                    }
                } else if let Some(cand) = self.yt_results.get(self.sel()).cloned() {
                    let url = cand.url.clone();
                    let title = cand.title.clone();
                    self.run_action(format!("Queued download: {}", title), move |c| {
                        c.init_url(&url).map(|_| ())
                    });
                }
            }
            View::Downloads => {
                let dl = self.downloads_snapshot();
                let chosen = {
                    let idxs = self.download_indices(&dl);
                    idxs.get(self.sel())
                        .and_then(|i| dl.get(*i))
                        .cloned()
                };
                if let Some(job) = chosen {
                    if job.status == "failed" {
                        let id = job.id;
                        self.run_action(format!("Retry job #{}", id), move |c| {
                            c.retry_download(id).map(|_| ())
                        });
                    } else if job.status == "done" {
                        self.play_song(&job.name);
                    } else {
                        self.set_status(
                            format!("Job #{} is {}", job.id, job.status),
                            StatusKind::Info,
                        );
                    }
                }
            }
            View::History => {
                let chosen = {
                    let idxs = self.history_indices();
                    idxs.get(self.sel())
                        .and_then(|i| self.history.get(*i))
                        .and_then(|h| h.song_name.clone())
                };
                if let Some(name) = chosen {
                    self.play_song(&name);
                }
            }
            View::Stats => {
                let chosen = self
                    .stats
                    .as_ref()
                    .and_then(|s| s.top_songs.get(self.sel()))
                    .and_then(|t| t.name.clone());
                if let Some(name) = chosen {
                    self.play_song(&name);
                }
            }
            View::Settings => {
                let row = self.sel();
                let (kind, text) = if row == 0 {
                    (InputKind::Host, self.host.clone())
                } else {
                    (InputKind::Port, self.port.to_string())
                };
                let orig = text.clone();
                self.input = Some(Input { kind, text, orig });
            }
        }
    }

    fn queue_remove_sel(&mut self) {
        let pos = (self.sel() + 1) as i64;
        let len = self
            .queue_snapshot()
            .map(|q| q.queue.len())
            .unwrap_or(0);
        if (pos as usize) <= len {
            self.run_action(format!("Removed #{}", pos), move |c| {
                c.queue_remove(pos).map(|_| ())
            });
        }
    }

    fn queue_add_sel(&mut self) {
        let chosen = {
            let idxs = self.song_indices();
            idxs.get(self.sel())
                .and_then(|i| self.songs.get(*i))
                .map(|s| s.name.clone())
        };
        if let Some(name) = chosen {
            let q = name.clone();
            self.run_action(format!("Added to queue: {}", name), move |c| {
                c.add(&q).map(|_| ())
            });
        }
    }

    fn save_settings(&self) {
        let path = config_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            &path,
            format!("host={}\nport={}\n", self.host, self.port),
        );
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("sjnmusic-tui.conf");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("sjnmusic-tui.conf");
    }
    PathBuf::from("sjnmusic-tui.conf")
}

/// Load saved host/port. Returns `None` when the file is missing or invalid.
pub fn load_settings() -> Option<(String, u16)> {
    let text = std::fs::read_to_string(config_path()).ok()?;
    let mut host: Option<String> = None;
    let mut port: Option<u16> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("host=") {
            if !v.trim().is_empty() {
                host = Some(v.trim().to_string());
            }
        } else if let Some(v) = line.strip_prefix("port=") {
            port = v.trim().parse::<u16>().ok();
        }
    }
    Some((host?, port?))
}

/// Poll now-playing, queue and downloads once per second into `snapshot`.
pub fn spawn_poll_worker(client: DaemonClient, snapshot: Arc<Mutex<Snapshot>>) {
    thread::spawn(move || {
        loop {
            let np = client.now_playing();
            let q = client.queue();
            let dl = client.downloads();
            {
                let mut s = snapshot.lock().unwrap();
                match np {
                    Ok(v) => {
                        s.now = Some(v);
                        s.error = None;
                    }
                    Err(e) => s.error = Some(e.to_string()),
                }
                if let Ok(v) = q {
                    s.queue = Some(v);
                }
                if let Ok(v) = dl {
                    s.downloads = v;
                }
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

fn contains(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(needle)
}

fn song_matches(s: &Song, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    contains(&s.name, needle)
        || s.title.as_deref().is_some_and(|v| contains(v, needle))
        || s.artist.as_deref().is_some_and(|v| contains(v, needle))
        || s.album.as_deref().is_some_and(|v| contains(v, needle))
}

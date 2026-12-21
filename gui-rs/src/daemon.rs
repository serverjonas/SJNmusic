//! Sync HTTP client wrapping `ureq` plus typed responses for every daemon
//! endpoint. Keeps the surface tiny — every method maps onto exactly one
//! route, so adding endpoints usually means adding a struct + one method.
//!
//! The daemon returns JSON for every route, with errors shaped like
//! `{"error": "..."}` and a non-2xx status. We turn this into a
//! `DaemonError::Api { status, message }` so callers can render the
//! message in a toast without losing the HTTP code.

#![allow(dead_code)] // silenced for compile: the typed Response structs and
                      // many endpoint methods (help, search, volume_info,
                      // repeat_mode, play/add/delete/pause/resume/skip/
                      // seek/set_volume/set_repeat/shuffle/clear/init_batch)
                      // are kept as the canonical `DaemonClient` API even
                      // though the GUI's fire-and-forget path uses
                      // `post_action` instead. Removing them would force
                      // future callers to re-add typed responses.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ureq::{Agent, AgentBuilder};

const DEFAULT_TIMEOUT_MS: u64 = 8000;
const _: Duration = Duration::from_millis(DEFAULT_TIMEOUT_MS);

/// One row from `GET /songs` / search responses.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Song {
    pub id: i64,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,

    // Metadata (all nullable on the daemon).
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub album_artist: Option<String>,
    #[serde(default)]
    pub composer: Option<String>,
    #[serde(default)]
    pub genre: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub release_year: Option<i64>,
    #[serde(default)]
    pub track_number: Option<i64>,
    #[serde(default)]
    pub track_total: Option<i64>,
    #[serde(default)]
    pub disc_number: Option<i64>,
    #[serde(default)]
    pub disc_total: Option<i64>,
    #[serde(default)]
    pub isrc: Option<String>,
    #[serde(default)]
    pub musicbrainz_recording_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_release_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_release_group_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_artist_id: Option<String>,
    #[serde(default)]
    pub acoustid_id: Option<String>,
    #[serde(default)]
    pub acoustid_score: Option<f64>,
    #[serde(default)]
    pub metadata_source: Option<String>,
    #[serde(default)]
    pub metadata_confidence: Option<f64>,
    #[serde(default)]
    pub metadata_last_updated_at: Option<i64>,
    #[serde(default)]
    pub metadata_last_checked_at: Option<i64>,
    #[serde(default)]
    pub metadata_status: Option<String>,
    #[serde(default)]
    pub metadata_error: Option<String>,

    // Original source (permanent; never changed by scans).
    #[serde(default)]
    pub source_type: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub source_identifier: Option<String>,
    #[serde(default)]
    pub source_title: Option<String>,
    #[serde(default)]
    pub source_platform: Option<String>,
    #[serde(default)]
    pub source_created_at: Option<i64>,
    #[serde(default)]
    pub source_metadata: Option<String>,

    /// 1..5 stars, `None` = unrated.
    #[serde(default)]
    pub rating: Option<i64>,
}

/// `[metadata]` section of the daemon config. Mirrors
/// `daemon::config::MetadataConfig`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetadataSettings {
    pub auto_recognize: bool,
    pub write_tags: bool,
    pub acoustid_api_key: String,
    pub min_confidence: f64,
    pub multi_match_policy: String,
    pub use_musicbrainz: bool,
    pub user_agent: String,
    pub musicbrainz_endpoint: String,
    pub acoustid_endpoint: String,
    pub cache_days: u64,
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            auto_recognize: true,
            write_tags: true,
            acoustid_api_key: String::new(),
            min_confidence: 0.7,
            multi_match_policy: "skip".to_string(),
            use_musicbrainz: true,
            user_agent: "sjnmusicd/0.1 (https://github.com/sjnmusic)".to_string(),
            musicbrainz_endpoint: "https://musicbrainz.org/ws/2/".to_string(),
            acoustid_endpoint: "https://api.acoustid.org/v2/lookup".to_string(),
            cache_days: 30,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataStatus {
    #[serde(default)]
    pub acoustid_configured: bool,
    #[serde(default)]
    pub musicbrainz_enabled: bool,
    #[serde(default)]
    pub fpcalc_available: bool,
    #[serde(default)]
    pub auto_recognize: bool,
    #[serde(default)]
    pub write_tags: bool,
    #[serde(default)]
    pub total_songs: i64,
    #[serde(default)]
    pub complete_songs: i64,
    #[serde(default)]
    pub missing_songs: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScanResult {
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub already_complete: i64,
    #[serde(default)]
    pub missing: i64,
    #[serde(default)]
    pub scanned: i64,
    #[serde(default)]
    pub recognized: i64,
    #[serde(default)]
    pub not_recognized: i64,
    #[serde(default)]
    pub skipped: i64,
    #[serde(default)]
    pub updated_database: i64,
    #[serde(default)]
    pub updated_files: i64,
    #[serde(default)]
    pub errors: i64,
    #[serde(default)]
    pub cancelled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScanStatus {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub finished: bool,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub already_complete: i64,
    #[serde(default)]
    pub missing: i64,
    #[serde(default)]
    pub processed: i64,
    #[serde(default)]
    pub recognized: i64,
    #[serde(default)]
    pub not_recognized: i64,
    #[serde(default)]
    pub skipped: i64,
    #[serde(default)]
    pub updated_database: i64,
    #[serde(default)]
    pub updated_files: i64,
    #[serde(default)]
    pub errors: i64,
    #[serde(default)]
    pub current_song: Option<String>,
    #[serde(default)]
    pub current_step: Option<String>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    #[serde(default)]
    pub result: Option<ScanResult>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceTestResult {
    pub ok: bool,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueuedResponse {
    #[serde(default)]
    pub queued: bool,
    #[serde(default)]
    pub song_id: i64,
}

/// One yt-dlp candidate from `GET /search/yt`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct YtCandidate {
    pub id: String,
    pub title: String,
    pub uploader: String,
    pub duration_secs: f64,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    /// yt-dlp's reported view count (`0.0` when unavailable). Surfaced so
    /// the picker can show popularity context for same-song uploads.
    #[serde(default)]
    pub view_count: f64,
}

/// Per-signal score that `GET /search/yt/ranked` attaches to every
/// candidate. The daemon ranks by `score` and surfaces this
/// breakdown for the GUI to render as badges / tooltips so the user
/// sees *why* a particular result won.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScoreBreakdown {
    pub total: i32,
    #[serde(default)]
    pub official_channel: i32,
    #[serde(default)]
    pub official_phrase: i32,
    #[serde(default)]
    pub title_match: i32,
    #[serde(default)]
    pub artist_match: i32,
    #[serde(default)]
    pub duration: i32,
    #[serde(default)]
    pub fan_upload: i32,
    #[serde(default)]
    pub lyrics: i32,
    #[serde(default)]
    pub reaction: i32,
    #[serde(default)]
    pub remix: i32,
    #[serde(default)]
    pub live: i32,
    #[serde(default)]
    pub spam: i32,
    #[serde(default)]
    pub instrumental: i32,
    #[serde(default)]
    pub karaoke: i32,
    // Newer-daemon fields; ignored by older daemons via `#[serde(default)]`.
    #[serde(default)]
    pub title_similarity: i32,
    #[serde(default)]
    pub artist_similarity: i32,
    #[serde(default)]
    pub view_count: i32,
    #[serde(default)]
    pub cover: i32,
    #[serde(default)]
    pub type_beat: i32,
    #[serde(default)]
    pub compilation: i32,
}

/// `GET /search/yt/ranked` candidate: a `YtCandidate` + score +
/// detected flags (`official`, `lyrics`, `live`, `reaction`,
/// `remix`, `nightcore`, etc.). Sorted server-side by `score`
/// descending.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RankedCandidate {
    pub id: String,
    pub title: String,
    pub uploader: String,
    pub duration_secs: f64,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    pub score: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakdown: Option<ScoreBreakdown>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
}

/// Why the daemon's `/pick` auto-selected a candidate (margin vs
/// required margin, equivalence info). Sent alongside `PickResponse::Auto`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AutoPickMeta {
    pub margin: i32,
    pub required_margin: i32,
    pub equivalent_count: usize,
}

/// `GET /pick` response. Tagged enum so the GUI can branch on the
/// `kind` discriminator:
/// - `auto` → proceeds straight to `/init` with `url`,
/// - `needs_choice` → shows the picker (`candidates`),
/// - `empty` → surfaces the error to the user.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PickResponse {
    Auto {
        url: String,
        title: String,
        uploader: String,
        score: i32,
        duration_secs: f64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        flags: Vec<String>,
        /// Newer-daemon field; `None` for older daemons.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<AutoPickMeta>,
    },
    NeedsChoice {
        candidates: Vec<RankedCandidate>,
        top_score: i32,
        runner_up_score: i32,
        margin: i32,
    },
    Empty {
        message: String,
    },
}

/// One persistent playlist with its member songs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub songs: Vec<Song>,
}

/// Rule set of a smart (automatic) playlist. Mirrors the daemon's
/// `SmartPlaylistRules`; `None` fields do not filter.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SmartPlaylistRules {
    #[serde(default)]
    pub genre: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub min_rating: Option<i64>,
    #[serde(default)]
    pub min_year: Option<i64>,
    #[serde(default)]
    pub max_year: Option<i64>,
    #[serde(default)]
    pub played_within_days: Option<i64>,
    #[serde(default)]
    pub not_played_days: Option<i64>,
    #[serde(default)]
    pub min_plays: Option<i64>,
    #[serde(default)]
    pub max_plays: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub sort: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SmartPlaylist {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub rules: SmartPlaylistRules,
    #[serde(default)]
    pub song_count: usize,
    #[serde(default)]
    pub songs: Vec<Song>,
}

/// One album from `GET /albums`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Album {
    pub name: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub song_count: usize,
    #[serde(default)]
    pub cover_song_id: i64,
    #[serde(default)]
    pub songs: Vec<Song>,
}

/// `GET /playlists/{name}/add`/`reorder`/`duplicate`/`get` ack.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaylistWithAdded {
    pub playlist: Playlist,
    pub added: Option<Song>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub song_id: i64,
    pub song_name: Option<String>,
    pub played_at: i64,
    pub duration_secs_played: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stats {
    pub total_plays: i64,
    pub total_secs: i64,
    pub top_songs: Vec<TopSong>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TopSong {
    pub song_id: i64,
    pub name: Option<String>,
    pub plays: i64,
    pub total_secs: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadJob {
    pub id: i64,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub song_id: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueSnapshot {
    pub queue: Vec<Song>,
    #[serde(default)]
    pub current: Option<Song>,
    pub repeat: String,
    #[serde(default = "default_mode")]
    pub mode: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SmartStatus {
    pub active: bool,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub current: Option<Song>,
    #[serde(default)]
    pub queue: Vec<Song>,
    #[serde(default)]
    pub queue_size: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NowPlaying {
    #[serde(default)]
    pub current: Option<Song>,
    #[serde(default)]
    pub queue_len: usize,
    #[serde(default)]
    pub elapsed_secs: f64,
    #[serde(default)]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub playing: bool,
    #[serde(default = "default_volume")]
    pub volume: f32,
    pub repeat: String,
    #[serde(default = "default_mode")]
    pub mode: String,
}

fn default_volume() -> f32 {
    1.0
}

fn default_mode() -> String {
    "normal".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub volume: f32,
    #[serde(default)]
    pub playing: bool,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadsList {
    pub downloads: Vec<DownloadJob>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SongsList {
    pub songs: Vec<Song>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchAllResult {
    pub matches: Vec<Song>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchYtResult {
    pub query: String,
    pub limit: usize,
    pub results: Vec<YtCandidate>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRankedResult {
    pub query: String,
    pub limit: usize,
    pub results: Vec<RankedCandidate>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryList {
    pub history: Vec<HistoryEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InitResponse {
    pub job_id: i64,
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InitBatchResponse {
    pub job_ids: Vec<i64>,
}

/// One file `/import` rejected, with the daemon's reason.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportFailure {
    pub path: String,
    pub error: String,
}

/// `POST /import` ack: songs that made it into the library plus any
/// per-file failures (a batch never fails as a whole).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportResponse {
    #[serde(default)]
    pub imported: Vec<Song>,
    #[serde(default)]
    pub failed: Vec<ImportFailure>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShuffledResponse {
    pub shuffled: bool,
    pub len: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClearedResponse {
    pub cleared: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayAllResponse {
    pub queued: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OkResponse {
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeletedResponse {
    pub deleted: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkipResponse {
    pub skipped: Option<Song>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepeatResponse {
    pub mode: String,
}

/// Error variants returned by the daemon HTTP layer. We surface both the
/// HTTP status and a human-readable message so the UI can render them.
#[derive(Debug, Clone)]
pub enum DaemonError {
    /// `{"error": "..."}` envelope from the daemon. Status preserved.
    Api { status: u16, message: String },
    /// Socket / DNS / connection failure.
    Transport(String),
    /// Response couldn't be parsed as JSON.
    Decode(String),
}

impl std::fmt::Display for DaemonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Api { status, message } => write!(f, "[{}] {}", status, message),
            Self::Transport(m) => write!(f, "transport: {}", m),
            Self::Decode(m) => write!(f, "decode: {}", m),
        }
    }
}

impl std::error::Error for DaemonError {}

/// Thin `Clone`-friendly HTTP client. Wrap in `Arc` and share between the
/// background poller and the UI thread (one socket pool, no contention).
#[derive(Clone)]
pub struct DaemonClient {
    /// Base URL, shared by all clones so a settings change applies to the
    /// poll worker and every view without recreating the client.
    base: Arc<std::sync::RwLock<String>>,
    agent: Agent,
}

impl DaemonClient {
    pub fn new(host: &str, port: u16) -> Self {
        let agent = AgentBuilder::new()
            .timeout(Duration::from_millis(DEFAULT_TIMEOUT_MS))
            .build();
        Self {
            base: Arc::new(std::sync::RwLock::new(format!("http://{}:{}", host, port))),
            agent,
        }
    }

    fn base_str(&self) -> String {
        self.base
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Change the daemon endpoint at runtime. Strips a leading scheme and
    /// trailing slash from `host` so `http://host/` and `host` both work.
    pub fn set_endpoint(&self, host: &str, port: u16) {
        let host = host.trim();
        let host = host
            .strip_prefix("http://")
            .or_else(|| host.strip_prefix("https://"))
            .unwrap_or(host);
        let host = host.trim_end_matches('/');
        let mut base = self.base.write().unwrap_or_else(|p| p.into_inner());
        *base = format!("http://{}:{}", host, port);
    }

    /// Public POST entry point for fire-and-forget UI actions. Returns the
    /// daemon's error message verbatim on a non-2xx response so callers
    /// (e.g. `fire_action` in `app.rs`) can surface it in toasts/logs.
    /// Transport failures are surfaced as `DaemonError::Transport`.
    pub fn post_action(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<(), DaemonError> {
        let url = format!("{}{}", self.base_str(), path);
        let result = self.agent.post(&url).send_json(ureq::json!(body.clone()));
        match result {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(status, resp)) => Err(read_api_error(status, resp)),
            Err(ureq::Error::Transport(e)) => Err(DaemonError::Transport(e.to_string())),
        }
    }

    /// Endpoint to which requests are sent. Useful for error messages.
    pub fn base(&self) -> String {
        self.base_str()
    }

    // ----------------------------------------------------------------
    // GET helpers
    // ----------------------------------------------------------------

    pub fn help(&self) -> Result<serde_json::Value, DaemonError> {
        self.get("/help")
    }

    pub fn now_playing(&self) -> Result<NowPlaying, DaemonError> {
        self.get("/now-playing")
    }

    pub fn queue(&self) -> Result<QueueSnapshot, DaemonError> {
        self.get("/queue")
    }

    pub fn downloads(&self) -> Result<Vec<DownloadJob>, DaemonError> {
        Ok(self.get::<DownloadsList>("/downloads")?.downloads)
    }

    pub fn songs(&self) -> Result<Vec<Song>, DaemonError> {
        Ok(self.get::<SongsList>("/songs")?.songs)
    }

    /// `/songs` with optional minimum rating and sort key
    /// (`name`, `rating`, `artist`, `album`, `year`, `duration`).
    pub fn songs_ordered(
        &self,
        min_rating: Option<i64>,
        sort: Option<&str>,
    ) -> Result<Vec<Song>, DaemonError> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(r) = min_rating {
            parts.push(format!("min_rating={r}"));
        }
        if let Some(s) = sort {
            parts.push(format!("sort={}", urlencoding::encode(s)));
        }
        let path = if parts.is_empty() {
            "/songs".to_string()
        } else {
            format!("/songs?{}", parts.join("&"))
        };
        Ok(self.get::<SongsList>(&path)?.songs)
    }

    /// Set (or clear, with `rating = 0`) a song's star rating.
    pub fn set_rating(&self, song_id: i64, rating: i64) -> Result<Song, DaemonError> {
        self.post_json(
            &format!("/songs/{song_id}/rating"),
            &serde_json::json!({"rating": rating}),
        )
    }

    /// Full detail row (metadata + source) for one song.
    pub fn song(&self, id: i64) -> Result<Song, DaemonError> {
        self.get(&format!("/songs/{id}"))
    }

    pub fn metadata_settings(&self) -> Result<MetadataSettings, DaemonError> {
        self.get("/metadata/settings")
    }

    pub fn save_metadata_settings(
        &self,
        settings: &MetadataSettings,
    ) -> Result<MetadataSettings, DaemonError> {
        let body = serde_json::to_value(settings)
            .map_err(|e| DaemonError::Decode(e.to_string()))?;
        self.post_json("/metadata/settings", &body)
    }

    pub fn metadata_status(&self) -> Result<MetadataStatus, DaemonError> {
        self.get("/metadata/status")
    }

    pub fn test_metadata_service(
        &self,
        service: &str,
    ) -> Result<ServiceTestResult, DaemonError> {
        self.post_json(
            "/metadata/test",
            &serde_json::json!({ "service": service }),
        )
    }

    pub fn start_scan(&self, force: bool) -> Result<ScanStatus, DaemonError> {
        self.post_json("/metadata/scan", &serde_json::json!({ "force": force }))
    }

    pub fn scan_status(&self) -> Result<ScanStatus, DaemonError> {
        self.get("/metadata/scan")
    }

    pub fn cancel_scan(&self) -> Result<serde_json::Value, DaemonError> {
        self.post_json("/metadata/scan/cancel", &serde_json::json!({}))
    }

    pub fn recognize_song(
        &self,
        song_id: i64,
        force: bool,
    ) -> Result<QueuedResponse, DaemonError> {
        self.post_json(
            "/metadata/recognize",
            &serde_json::json!({ "song_id": song_id, "force": force }),
        )
    }

    pub fn sync_song_to_file(&self, song_id: i64) -> Result<QueuedResponse, DaemonError> {
        self.post_json(
            "/metadata/sync",
            &serde_json::json!({ "song_id": song_id }),
        )
    }

    pub fn history(&self, limit: usize) -> Result<Vec<HistoryEntry>, DaemonError> {
        Ok(self.get::<HistoryList>(&format!("/history?limit={}", limit))?
            .history)
    }

    pub fn stats(&self) -> Result<Stats, DaemonError> {
        self.get("/stats")
    }

    pub fn playlists(&self) -> Result<Vec<Playlist>, DaemonError> {
        self.get("/playlists")
    }

    pub fn smart_playlists(&self) -> Result<Vec<SmartPlaylist>, DaemonError> {
        self.get("/smart-playlists")
    }

    pub fn get_smart_playlist(&self, name: &str) -> Result<SmartPlaylist, DaemonError> {
        self.get(&format!(
            "/smart-playlists/{}",
            urlencoding::encode(name)
        ))
    }

    pub fn save_smart_playlist(
        &self,
        name: &str,
        rules: &SmartPlaylistRules,
    ) -> Result<SmartPlaylist, DaemonError> {
        self.post_json(
            "/smart-playlists",
            &serde_json::json!({"name": name, "rules": rules}),
        )
    }

    pub fn update_smart_playlist(
        &self,
        old_name: &str,
        new_name: Option<&str>,
        rules: Option<&SmartPlaylistRules>,
    ) -> Result<SmartPlaylist, DaemonError> {
        let mut body = serde_json::Map::new();
        if let Some(n) = new_name {
            body.insert("name".to_string(), serde_json::json!(n));
        }
        if let Some(r) = rules {
            body.insert(
                "rules".to_string(),
                serde_json::to_value(r).unwrap_or(serde_json::Value::Null),
            );
        }
        self.patch(
            &format!("/smart-playlists/{}", urlencoding::encode(old_name)),
            &serde_json::Value::Object(body),
        )
    }

    pub fn delete_smart_playlist(&self, name: &str) -> Result<DeletedResponse, DaemonError> {
        self.del(&format!(
            "/smart-playlists/{}",
            urlencoding::encode(name)
        ))
    }

    pub fn play_smart_playlist(&self, name: &str) -> Result<SmartPlaylist, DaemonError> {
        self.post_json(
            &format!(
                "/smart-playlists/{}/play",
                urlencoding::encode(name)
            ),
            &serde_json::json!({}),
        )
    }

    pub fn albums(&self) -> Result<Vec<Album>, DaemonError> {
        Ok(self
            .get::<serde_json::Value>("/albums")?
            .get("albums")
            .cloned()
            .and_then(|v| serde_json::from_value::<Vec<Album>>(v).ok())
            .unwrap_or_default())
    }

    /// URL the image fetcher can download cover art from.
    pub fn cover_url(&self, song_id: i64) -> String {
        format!("{}/songs/{}/cover", self.base_str(), song_id)
    }

    pub fn get_playlist(&self, name: &str) -> Result<Playlist, DaemonError> {
        self.get(&format!("/playlists/{}", urlencoding::encode(name)))
    }

    pub fn search(&self, q: &str) -> Result<Song, DaemonError> {
        self.get(&format!("/search?q={}", urlencoding::encode(q)))
    }

    pub fn search_all(&self, q: &str) -> Result<Vec<Song>, DaemonError> {
        Ok(self
            .get::<SearchAllResult>(&format!("/search/all?q={}", urlencoding::encode(q)))?
            .matches)
    }

    pub fn search_yt(&self, q: &str, limit: usize) -> Result<Vec<YtCandidate>, DaemonError> {
        // `/search/yt` shells out to `yt-dlp ytsearchN:...` on the daemon
        // side, which can easily take 30+ seconds on a slow network — well
        // past the agent's 8 s default. Override per-request so the picker
        // doesn't ghost-fail with a transport timeout. All other
        // endpoints keep the default; the daemon's state lock is no
        // longer held during the search (see daemon state.rs), so other
        // GETs (now-playing, downloads, queue) keep flowing while a
        // search is in flight.
        Ok(self
            .get_with_timeout::<SearchYtResult>(
                &format!(
                    "/search/yt?q={}&limit={}",
                    urlencoding::encode(q),
                    limit
                ),
                Duration::from_secs(120),
            )?
            .results)
    }

    pub fn search_yt_ranked(
        &self,
        q: &str,
        limit: usize,
    ) -> Result<Vec<RankedCandidate>, DaemonError> {
        // `/search/yt/ranked` runs up to 3 variant `ytsearch` calls in
        // parallel inside the daemon (raw, "official video",
        // "official audio"), then dedupes and scores each candidate.
        // Worst-case latency is dominated by the slowest single
        // variant fetch, so we still budget ~180 s here.
        Ok(self
            .get_with_timeout::<SearchRankedResult>(
                &format!(
                    "/search/yt/ranked?q={}&limit={}",
                    urlencoding::encode(q),
                    limit
                ),
                Duration::from_secs(180),
            )?
            .results)
    }

    /// Auto-pick: returns either a single confidently-selected URL
    /// or the ranked candidates for the picker. Same high timeout
    /// as `search_yt_ranked` since the daemon does the same work.
    pub fn pick(
        &self,
        q: &str,
        limit: usize,
        margin: Option<i32>,
    ) -> Result<PickResponse, DaemonError> {
        let mut parts: Vec<String> = Vec::new();
        parts.push(format!("q={}", urlencoding::encode(q)));
        parts.push(format!("limit={limit}"));
        if let Some(m) = margin {
            parts.push(format!("margin={m}"));
        }
        self.get_with_timeout::<PickResponse>(
            &format!("/pick?{}", parts.join("&")),
            Duration::from_secs(180),
        )
    }

    pub fn volume_info(&self) -> Result<VolumeInfo, DaemonError> {
        self.get("/volume")
    }

    pub fn repeat_mode(&self) -> Result<RepeatResponse, DaemonError> {
        self.get("/repeat")
    }

    pub fn smart_status(&self) -> Result<SmartStatus, DaemonError> {
        self.get("/smart")
    }

    pub fn start_smart(&self) -> Result<SmartStatus, DaemonError> {
        self.post_json("/smart", &serde_json::json!({}))
    }

    pub fn stop_smart(&self) -> Result<SmartStatus, DaemonError> {
        self.post_json("/smart/stop", &serde_json::json!({}))
    }

    // ----------------------------------------------------------------
    // POST / PATCH / PUT / DELETE helpers
    // ----------------------------------------------------------------

    pub fn play(&self, query: &str) -> Result<Song, DaemonError> {
        self.post_json("/play", &serde_json::json!({"query": query}))
    }

    pub fn add(&self, query: &str) -> Result<Song, DaemonError> {
        self.post_json("/add", &serde_json::json!({"query": query}))
    }

    pub fn delete(&self, query: &str) -> Result<Song, DaemonError> {
        self.del_json("/del", &serde_json::json!({"query": query}))
    }

    pub fn pause(&self) -> Result<OkResponse, DaemonError> {
        self.post_json("/pause", &serde_json::json!({}))
    }

    pub fn resume(&self) -> Result<OkResponse, DaemonError> {
        self.post_json("/resume", &serde_json::json!({}))
    }

    pub fn skip(&self) -> Result<SkipResponse, DaemonError> {
        self.post_json("/skip", &serde_json::json!({}))
    }

    pub fn seek(&self, secs: f64) -> Result<OkResponse, DaemonError> {
        self.post_json("/seek", &serde_json::json!({"secs": secs}))
    }

    pub fn set_volume(&self, vol: f32) -> Result<OkResponse, DaemonError> {
        self.post_json("/volume", &serde_json::json!({"vol": vol}))
    }

    pub fn set_repeat(&self, mode: &str) -> Result<RepeatResponse, DaemonError> {
        self.post_json("/repeat", &serde_json::json!({"mode": mode}))
    }

    pub fn shuffle(&self) -> Result<ShuffledResponse, DaemonError> {
        self.post_json("/queue/shuffle", &serde_json::json!({}))
    }

    pub fn clear(&self) -> Result<ClearedResponse, DaemonError> {
        self.post_json("/queue/clear", &serde_json::json!({}))
    }

    /// Replace the queue with the entire library in random order.
    /// Server returns the number of songs queued (`{"queued": N}`).
    pub fn play_all(&self) -> Result<PlayAllResponse, DaemonError> {
        self.post_json("/play/all", &serde_json::json!({}))
    }

    pub fn init(&self, name: &str, url: Option<&str>) -> Result<InitResponse, DaemonError> {
        let mut body = serde_json::json!({"song": name, "name": name});
        if let Some(u) = url {
            body["url"] = serde_json::Value::String(u.to_string());
        }
        self.post_json("/init", &body)
    }

    pub fn init_batch(&self, songs: Vec<String>) -> Result<InitBatchResponse, DaemonError> {
        self.post_json("/init/batch", &serde_json::json!({"songs": songs}))
    }

    /// Re-queue a failed download job. The daemon returns the new job id.
    pub fn retry_download(&self, id: i64) -> Result<InitResponse, DaemonError> {
        self.post_json("/downloads/retry", &serde_json::json!({"id": id}))
    }

    /// Add a file that already exists on the daemon's machine to the
    /// library. The daemon copies it into its songs dir and probes the
    /// duration, so this returns the registered `Song`.
    pub fn import_file(&self, path: &str) -> Result<ImportResponse, DaemonError> {
        self.post_json("/import", &serde_json::json!({ "path": path }))
    }

    /// Upload one local file to `POST /import/upload` as a raw byte body.
    ///
    /// This works with a remote daemon: the bytes travel over HTTP instead
    /// of the daemon trying to read a path that only exists here. The
    /// daemon validates the file as audio, keeps its embedded tags and
    /// applies the same 500 MiB limit as its URL download path.
    ///
    /// `progress` is called with `(bytes_sent, total_bytes)` after every
    /// chunk, so the UI can show a real bar rather than a spinner.
    pub fn import_upload<F>(
        &self,
        path: &std::path::Path,
        progress: F,
    ) -> Result<ImportResponse, DaemonError>
    where
        F: FnMut(u64, u64),
    {
        let meta = std::fs::metadata(path)
            .map_err(|e| DaemonError::Transport(format!("{}: {e}", path.display())))?;
        let total = meta.len();
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| DaemonError::Transport("file name is not valid UTF-8".to_string()))?;
        let url = format!(
            "{}/import/upload?name={}",
            self.base_str(),
            urlencoding::encode(filename)
        );
        let file = std::fs::File::open(path)
            .map_err(|e| DaemonError::Transport(format!("{}: {e}", path.display())))?;
        let mut progress = progress;
        let mut body = UploadProgress {
            inner: file,
            total,
            sent: 0,
            on_progress: &mut progress,
        };
        let result = self
            .agent
            .post(&url)
            .set("Content-Type", "application/octet-stream")
            .set("Content-Length", &total.to_string())
            .timeout(Duration::from_secs(600))
            .send(&mut body);
        match result {
            Ok(resp) => parse_response(resp),
            Err(ureq::Error::Status(status, resp)) => Err(read_api_error(status, resp)),
            Err(ureq::Error::Transport(e)) => Err(DaemonError::Transport(e.to_string())),
        }
    }

    pub fn create_playlist(&self, name: &str) -> Result<Playlist, DaemonError> {
        self.post_json("/playlists", &serde_json::json!({"name": name}))
    }

    pub fn delete_playlist(&self, name: &str) -> Result<DeletedResponse, DaemonError> {
        self.del(&format!("/playlists/{}", urlencoding::encode(name)))
    }

    pub fn rename_playlist(
        &self,
        old: &str,
        new: &str,
    ) -> Result<Playlist, DaemonError> {
        self.patch(
            &format!("/playlists/{}", urlencoding::encode(old)),
            &serde_json::json!({"name": new}),
        )
    }

    pub fn duplicate_playlist(
        &self,
        src: &str,
        dest: &str,
    ) -> Result<Playlist, DaemonError> {
        self.post_json(
            &format!("/playlists/{}/duplicate", urlencoding::encode(src)),
            &serde_json::json!({"name": dest}),
        )
    }

    pub fn add_to_playlist(
        &self,
        name: &str,
        query: &str,
    ) -> Result<PlaylistWithAdded, DaemonError> {
        self.post_json(
            &format!("/playlists/{}/add", urlencoding::encode(name)),
            &serde_json::json!({"query": query}),
        )
    }

    pub fn remove_from_playlist(
        &self,
        name: &str,
        song_id: i64,
    ) -> Result<Playlist, DaemonError> {
        self.del(&format!(
            "/playlists/{}/songs/{}",
            urlencoding::encode(name),
            song_id
        ))
    }

    pub fn reorder_playlist(
        &self,
        name: &str,
        from: usize,
        to: usize,
    ) -> Result<Playlist, DaemonError> {
        self.post_json(
            &format!("/playlists/{}/reorder", urlencoding::encode(name)),
            &serde_json::json!({"from": from, "to": to}),
        )
    }

    pub fn play_playlist(&self, name: &str) -> Result<Playlist, DaemonError> {
        self.post_json(
            &format!("/playlists/{}/play", urlencoding::encode(name)),
            &serde_json::json!({}),
        )
    }

    // ----------------------------------------------------------------
    // Generic request plumbing
    // ----------------------------------------------------------------

    fn get<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, DaemonError> {
        self._request_json("GET", path, None, None)
    }

    /// Like `get` but lets callers override the per-request timeout. Used
    /// only for endpoints that back onto slow subprocess calls (currently
    /// just `/search/yt`, since yt-dlp's first network round-trip can blow
    /// past the 8 s agent default).
    fn get_with_timeout<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        timeout: Duration,
    ) -> Result<T, DaemonError> {
        self._request_json("GET", path, None, Some(timeout))
    }

    fn post_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T, DaemonError> {
        self._request_json("POST", path, Some(body), None)
    }

    fn patch<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T, DaemonError> {
        self._request_json("PATCH", path, Some(body), None)
    }

    fn del_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T, DaemonError> {
        self._request_json("DELETE", path, Some(body), None)
    }

    fn del<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, DaemonError> {
        self._request_json("DELETE", path, None, None)
    }

    fn _request_json<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
        timeout: Option<Duration>,
    ) -> Result<T, DaemonError> {
        let url = format!("{}{}", self.base_str(), path);
        let req = match method {
            "GET" => self.agent.get(&url),
            "POST" => self.agent.post(&url),
            "PATCH" => self.agent.patch(&url),
            "PUT" => self.agent.put(&url),
            "DELETE" => self.agent.delete(&url),
            other => {
                return Err(DaemonError::Transport(format!(
                    "unsupported method {}",
                    other
                )))
            }
        };
        let req = match timeout {
            Some(t) => req.timeout(t),
            None => req,
        };
        let req = match body {
            Some(b) => req.send_json(ureq::json!(b.clone())),
            None => req.call(),
        };
        match req {
            Ok(resp) => parse_response(resp),
            Err(ureq::Error::Status(status, resp)) => {
                Err(read_api_error(status, resp))
            }
            Err(ureq::Error::Transport(e)) => Err(DaemonError::Transport(e.to_string())),
        }
    }
}

/// `Read` wrapper that reports how many bytes ureq has already sent. The
/// daemon ignores chunk sizes, so a plain reader is enough — no multipart
/// encoding and no extra dependency.
struct UploadProgress<'a, R: std::io::Read, F: FnMut(u64, u64)> {
    inner: R,
    total: u64,
    sent: u64,
    on_progress: &'a mut F,
}

impl<R: std::io::Read, F: FnMut(u64, u64)> std::io::Read for UploadProgress<'_, R, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.sent += n as u64;
        (self.on_progress)(self.sent, self.total);
        Ok(n)
    }
}

/// Common entry point for any `T: Deserialize`. Lives at top level so we
/// can call it from every variant of `_request*` without duplicating the
/// result-matching logic.
fn parse_response<T: for<'de> Deserialize<'de>>(
    resp: ureq::Response,
) -> Result<T, DaemonError> {
    let body = resp
        .into_string()
        .map_err(|e| DaemonError::Decode(e.to_string()))?;
    serde_json::from_str(&body).map_err(|e| DaemonError::Decode(format!("{}: {}", e, body)))
}

/// Try to read an `{"error": "..."}` envelope from a non-2xx response and
/// turn it into a `DaemonError::Api` so the UI can render the daemon's own
/// message verbatim.
fn read_api_error(status: u16, resp: ureq::Response) -> DaemonError {
    let text = resp.into_string().unwrap_or_default();
    let msg = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| {
            if text.is_empty() {
                format!("HTTP {}", status)
            } else {
                text
            }
        });
    DaemonError::Api { status, message: msg }
}

/// Convenience: share one `Arc<DaemonClient>` between worker + UI thread.
pub fn shared(host: &str, port: u16) -> Arc<DaemonClient> {
    Arc::new(DaemonClient::new(host, port))
}

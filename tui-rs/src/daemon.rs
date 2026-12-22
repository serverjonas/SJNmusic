//! Sync HTTP client for `sjnmusicd` with typed responses.
//! One method per daemon route, same shape as `gui-rs/src/daemon.rs`.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ureq::{Agent, AgentBuilder};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);

/// One row from `GET /songs` and other song lists.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Song {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub rating: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub songs: Vec<Song>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct DownloadJob {
    pub id: i64,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub song_id: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct QueueSnapshot {
    #[serde(default)]
    pub queue: Vec<Song>,
    #[serde(default)]
    pub current: Option<Song>,
    #[serde(default)]
    pub repeat: String,
    #[serde(default)]
    pub mode: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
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
    #[serde(default)]
    pub volume: f32,
    #[serde(default)]
    pub repeat: String,
    #[serde(default)]
    pub mode: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HistoryEntry {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub song_id: i64,
    #[serde(default)]
    pub song_name: Option<String>,
    #[serde(default)]
    pub duration_secs_played: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Stats {
    #[serde(default)]
    pub total_plays: i64,
    #[serde(default)]
    pub total_secs: i64,
    #[serde(default)]
    pub top_songs: Vec<TopSong>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TopSong {
    #[serde(default)]
    pub song_id: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub plays: i64,
    #[serde(default)]
    pub total_secs: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RankedCandidate {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub uploader: String,
    #[serde(default)]
    pub duration_secs: f64,
    pub url: String,
    #[serde(default)]
    pub score: i32,
    #[serde(default)]
    pub flags: Vec<String>,
}

#[derive(Deserialize)]
struct SongsList {
    #[serde(default)]
    songs: Vec<Song>,
}

#[derive(Deserialize)]
struct DownloadsList {
    #[serde(default)]
    downloads: Vec<DownloadJob>,
}

#[derive(Deserialize)]
struct HistoryList {
    #[serde(default)]
    history: Vec<HistoryEntry>,
}

#[derive(Deserialize)]
struct SearchRankedResult {
    #[serde(default)]
    results: Vec<RankedCandidate>,
}

#[derive(Debug, Clone)]
pub enum DaemonError {
    Api { status: u16, message: String },
    Transport(String),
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

/// Thin `Clone`-friendly HTTP client. One base URL is shared between all
/// clones, so a Settings change applies to the poll worker and every action.
#[derive(Clone)]
pub struct DaemonClient {
    base: Arc<RwLock<String>>,
    agent: Agent,
}

impl DaemonClient {
    pub fn new(host: &str, port: u16) -> Self {
        let agent = AgentBuilder::new().timeout(DEFAULT_TIMEOUT).build();
        Self {
            base: Arc::new(RwLock::new(format!("http://{}:{}", host, port))),
            agent,
        }
    }

    /// Change the daemon endpoint at runtime.
    pub fn set_endpoint(&self, host: &str, port: u16) {
        let host = host.trim();
        let host = host
            .strip_prefix("http://")
            .or_else(|| host.strip_prefix("https://"))
            .unwrap_or(host);
        let host = host.trim_end_matches('/');
        *self.base.write().unwrap_or_else(|p| p.into_inner()) =
            format!("http://{}:{}", host, port);
    }

    pub fn base(&self) -> String {
        self.base.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    // ---------------------------------------------------------------- GET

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

    pub fn playlists(&self) -> Result<Vec<Playlist>, DaemonError> {
        self.get("/playlists")
    }

    pub fn history(&self, limit: usize) -> Result<Vec<HistoryEntry>, DaemonError> {
        Ok(self
            .get::<HistoryList>(&format!("/history?limit={}", limit))?
            .history)
    }

    pub fn stats(&self) -> Result<Stats, DaemonError> {
        self.get("/stats")
    }

    /// Ranked yt-dlp candidates. Can take a long time on a slow network.
    pub fn search_yt_ranked(
        &self,
        q: &str,
        limit: usize,
    ) -> Result<Vec<RankedCandidate>, DaemonError> {
        let path = format!(
            "/search/yt/ranked?q={}&limit={}",
            urlencoding::encode(q),
            limit
        );
        Ok(self
            .request::<SearchRankedResult>("GET", &path, None, Some(Duration::from_secs(180)))?
            .results)
    }

    // ------------------------------------------------------------- actions

    pub fn play(&self, query: &str) -> Result<serde_json::Value, DaemonError> {
        self.post("/play", serde_json::json!({ "query": query }))
    }

    pub fn add(&self, query: &str) -> Result<serde_json::Value, DaemonError> {
        self.post("/add", serde_json::json!({ "query": query }))
    }

    pub fn pause(&self) -> Result<serde_json::Value, DaemonError> {
        self.post("/pause", serde_json::json!({}))
    }

    pub fn resume(&self) -> Result<serde_json::Value, DaemonError> {
        self.post("/resume", serde_json::json!({}))
    }

    pub fn skip(&self) -> Result<serde_json::Value, DaemonError> {
        self.post("/skip", serde_json::json!({}))
    }

    pub fn set_volume(&self, volume: f32) -> Result<serde_json::Value, DaemonError> {
        self.post("/volume", serde_json::json!({ "vol": volume }))
    }

    pub fn shuffle(&self) -> Result<serde_json::Value, DaemonError> {
        self.post("/queue/shuffle", serde_json::json!({}))
    }

    pub fn clear(&self) -> Result<serde_json::Value, DaemonError> {
        self.post("/queue/clear", serde_json::json!({}))
    }

    /// Jump to queue position `pos` (1-based) and drop everything before it.
    pub fn queue_jump(&self, pos: i64) -> Result<serde_json::Value, DaemonError> {
        self.post("/queue/jump", serde_json::json!({ "pos": pos }))
    }

    /// Remove queue position `pos` (1-based).
    pub fn queue_remove(&self, pos: i64) -> Result<serde_json::Value, DaemonError> {
        self.post("/queue/remove", serde_json::json!({ "pos": pos }))
    }

    pub fn play_playlist(&self, name: &str) -> Result<serde_json::Value, DaemonError> {
        self.post(
            &format!("/playlists/{}/play", urlencoding::encode(name)),
            serde_json::json!({}),
        )
    }

    pub fn init_url(&self, url: &str) -> Result<serde_json::Value, DaemonError> {
        self.post(
            "/init",
            serde_json::json!({ "url": url, "name": url }),
        )
    }

    pub fn retry_download(&self, id: i64) -> Result<serde_json::Value, DaemonError> {
        self.post("/downloads/retry", serde_json::json!({ "id": id }))
    }

    // ------------------------------------------------------------ plumbing

    fn get<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, DaemonError> {
        self.request("GET", path, None, None)
    }

    fn post<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: serde_json::Value,
    ) -> Result<T, DaemonError> {
        self.request("POST", path, Some(&body), None)
    }

    fn request<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
        timeout: Option<Duration>,
    ) -> Result<T, DaemonError> {
        let url = format!("{}{}", self.base(), path);
        let req = match method {
            "GET" => self.agent.get(&url),
            "POST" => self.agent.post(&url),
            other => {
                return Err(DaemonError::Transport(format!(
                    "unsupported method {}",
                    other
                )));
            }
        };
        let req = match timeout {
            Some(t) => req.timeout(t),
            None => req,
        };
        let result = match body {
            Some(b) => req.send_json(b.clone()),
            None => req.call(),
        };
        match result {
            Ok(resp) => {
                let text = resp
                    .into_string()
                    .map_err(|e| DaemonError::Decode(e.to_string()))?;
                serde_json::from_str(&text)
                    .map_err(|e| DaemonError::Decode(format!("{}: {}", e, text)))
            }
            Err(ureq::Error::Status(status, resp)) => {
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
                Err(DaemonError::Api {
                    status,
                    message: msg,
                })
            }
            Err(ureq::Error::Transport(e)) => Err(DaemonError::Transport(e.to_string())),
        }
    }
}

/// Format seconds as `M:SS`.
pub fn mmss(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

use std::fs;

use log::{debug, info, warn};
use serde::{Deserialize, Serialize};

use crate::paths::config_path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Bind host. Use "127.0.0.1" for local-only, "0.0.0.0" to expose on the network.
    pub host: String,
    /// Port to bind the HTTP server on.
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 14567,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingConfig {
    /// Log filter: trace, debug, info, warn, error
    pub level: String,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
        }
    }
}

/// Library / filesystem configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryConfig {
    /// Directory where downloaded songs live. Defaults to
    /// `$HOME/.sjn/music/songs`. May be absolute or relative to the config file.
    #[serde(default)]
    pub music_dir: Option<String>,
    /// Maximum number of songs allowed in the playback queue. 0 = unlimited.
    #[serde(default)]
    pub max_queue_size: usize,
    /// Default repeat mode used on daemon start: one of "off", "one", "all".
    #[serde(default)]
    pub default_repeat: String,
}

impl Default for LibraryConfig {
    fn default() -> Self {
        Self {
            music_dir: None,
            max_queue_size: 0,
            default_repeat: "off".to_string(),
        }
    }
}

/// Controls how fuzzy search behaves and which routes /search and /search/all use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    /// Jaro-Winkler score in [0.0, 1.0] below which fuzzy matches are rejected.
    #[serde(default = "default_fuzzy")]
    pub fuzzy_threshold: f64,
}

fn default_fuzzy() -> f64 {
    0.65
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            fuzzy_threshold: default_fuzzy(),
        }
    }
}

/// Controls how /init's interactive search picker behaves before downloading
/// a song. The full picker lives in the CLI; the daemon just exposes how many
/// candidates to fetch by default and how to invoke `yt-dlp`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadConfig {
    /// Default number of yt-dlp search candidates shown to the user before a
    /// download is started. Users can override per-call via `/search/yt?limit=N`.
    #[serde(default = "default_search_count")]
    pub search_count: usize,
}

fn default_search_count() -> usize {
    3
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            search_count: default_search_count(),
        }
    }
}

/// Automatic music-metadata recognition via AcoustID + MusicBrainz.
///
/// Every field is optional/defaulted so existing config files keep
/// parsing untouched. The AcoustID key is deliberately NOT hard-coded:
/// without a configured key the scanner simply reports "not configured"
/// and the library keeps working exactly as before.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetadataConfig {
    /// Automatically recognize songs after import/download.
    #[serde(default = "default_true")]
    pub auto_recognize: bool,
    /// Write recognized metadata back into the audio file's tags.
    #[serde(default = "default_true")]
    pub write_tags: bool,
    /// AcoustID client API key (https://acoustid.org/new-application).
    #[serde(default)]
    pub acoustid_api_key: String,
    /// Minimum AcoustID score in [0, 1] accepted for automatic matching.
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f64,
    /// What to do when several AcoustID candidates are equally good:
    /// "skip" (mark as ambiguous, keep existing data) or "best" (take the
    /// highest-scored candidate).
    #[serde(default = "default_multi_match")]
    pub multi_match_policy: String,
    /// Enrich AcoustID hits with MusicBrainz recording data.
    #[serde(default = "default_true")]
    pub use_musicbrainz: bool,
    /// HTTP User-Agent (MusicBrainz requires a meaningful one).
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
    #[serde(default = "default_musicbrainz_endpoint")]
    pub musicbrainz_endpoint: String,
    #[serde(default = "default_acoustid_endpoint")]
    pub acoustid_endpoint: String,
    /// How long HTTP lookup results may be reused from the local cache.
    /// `0` disables cache reads (force scans always bypass it).
    #[serde(default = "default_cache_days")]
    pub cache_days: u64,
}

fn default_true() -> bool {
    true
}

fn default_min_confidence() -> f64 {
    0.7
}

fn default_multi_match() -> String {
    "skip".to_string()
}

fn default_user_agent() -> String {
    "sjnmusicd/0.1 (https://github.com/sjnmusic)".to_string()
}

fn default_musicbrainz_endpoint() -> String {
    "https://musicbrainz.org/ws/2/".to_string()
}

fn default_acoustid_endpoint() -> String {
    "https://api.acoustid.org/v2/lookup".to_string()
}

fn default_cache_days() -> u64 {
    30
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            auto_recognize: true,
            write_tags: true,
            acoustid_api_key: String::new(),
            min_confidence: default_min_confidence(),
            multi_match_policy: default_multi_match(),
            use_musicbrainz: true,
            user_agent: default_user_agent(),
            musicbrainz_endpoint: default_musicbrainz_endpoint(),
            acoustid_endpoint: default_acoustid_endpoint(),
            cache_days: default_cache_days(),
        }
    }
}

impl MetadataConfig {
    pub fn acoustid_configured(&self) -> bool {
        !self.acoustid_api_key.trim().is_empty()
    }

    pub fn multi_match_policy(&self) -> MultiMatchPolicy {
        match self.multi_match_policy.trim().to_ascii_lowercase().as_str() {
            "best" | "take_best" => MultiMatchPolicy::Best,
            _ => MultiMatchPolicy::Skip,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiMatchPolicy {
    Skip,
    Best,
}

/// Adaptive Smart playback tuning. Every field has a default so older
/// config files keep working unchanged. Weights are deliberately kept in
/// one place instead of being scattered through the recommendation code.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartConfig {
    /// Number of upcoming tracks Smart keeps in the rolling queue.
    pub queue_size: usize,
    /// Number of recently played tracks Smart tries not to repeat.
    pub recent_window: usize,
    /// Multiplier applied to listening events from the active Smart session.
    /// This is what makes Smart adapt quickly to the current mood.
    pub session_weight: f64,
    /// Utility added when a track is listened to completely.
    pub complete_bonus: f64,
    /// Utility subtracted when a track is skipped at position 0.
    pub skip_penalty: f64,
    /// Curve for the skip penalty: penalty * (1 - fraction) ^ skip_curve.
    /// Larger values make late skips much less negative.
    pub skip_curve: f64,
    /// Bonus per log-scaled total play count (repeated listening).
    pub repeat_bonus: f64,
    /// Bonus for a track that has not been played for recency_days.
    pub recency_bonus: f64,
    /// Days without play needed for the full recency bonus.
    pub recency_days: f64,
    /// Bonus for tracks that have never been played (exploration).
    pub new_track_bonus: f64,
    /// Half-life in days for decaying older historical listening events.
    pub history_half_life_days: f64,
    /// Constant added to every candidate weight so the selector explores.
    pub exploration: f64,
    /// Softmax temperature; lower values make score differences stronger.
    pub temperature: f64,
}

impl Default for SmartConfig {
    fn default() -> Self {
        Self {
            queue_size: 5,
            recent_window: 20,
            session_weight: 8.0,
            complete_bonus: 1.0,
            skip_penalty: 1.0,
            skip_curve: 1.5,
            repeat_bonus: 0.15,
            recency_bonus: 0.3,
            recency_days: 14.0,
            new_track_bonus: 0.4,
            history_half_life_days: 30.0,
            exploration: 0.25,
            temperature: 2.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
    #[serde(default)]
    pub library: LibraryConfig,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default)]
    pub download: DownloadConfig,
    #[serde(default)]
    pub metadata: MetadataConfig,
    #[serde(default)]
    pub smart: SmartConfig,
    /// When `true`, the daemon requires `Authorization: Bearer <token>`
    /// for any request whose peer is NOT a loopback address. The matching
    /// `auth_token` is auto-generated at startup if it is still empty
    /// (see `daemon::run`), then persisted to disk via
    /// [`Config::save`] so subsequent restarts reuse the same token.
    #[serde(default)]
    pub auth_enabled: bool,
    /// Bearer credential compared against incoming `Authorization` headers
    /// when `auth_enabled = true`. Empty string disables auth entirely
    /// regardless of the `auth_enabled` flag — the daemon treats any
    /// `auth_token == ""` as "no token configured, allow all remote".
    #[serde(default)]
    pub auth_token: String,
}

impl Config {
    /// Persist the current `Config` back to its TOML file. Used by the
    /// daemon only after a new bearer token has been auto-generated at
    /// startup, so the same token is reusable across restarts. Falls
    /// back silently on serialization/write failures — the daemon will
    /// still boot with the in-memory token, it just won't survive a
    /// restart (and will log a warning about that).
    pub fn save(&self) -> std::io::Result<()> {
        let path = config_path();
        let serialized = toml::to_string_pretty(self).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
        })?;
        fs::write(&path, serialized)
    }

    /// Persist only the `[metadata]` section, preserving every other
    /// section in the file. Used by the GUI's Music Metadata settings.
    pub fn save_metadata(metadata: &MetadataConfig) -> std::io::Result<()> {
        // Load first so unknown/user-edited sections survive the rewrite.
        let mut cfg = Config::load();
        cfg.metadata = metadata.clone();
        cfg.save()
    }

    /// Load configuration from the TOML file. If the file does not exist, create
    /// it with sensible defaults (plus comments explaining every field) so the
    /// daemon can be configured on first run.
    pub fn load() -> Self {
        let path = config_path();

        if !std::path::Path::new(&path).exists() {
            warn!("Config not found at {path}, creating default config");
            let cfg = Config::default();
            if let Some(parent) = std::path::Path::new(&path).parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    warn!("Failed to create config dir {parent:?}: {e}");
                }
            }
            if let Err(e) = fs::write(&path, default_config_template()) {
                warn!("Failed to write default config: {e}");
            } else {
                info!("Wrote default config to {path}");
            }
            return cfg;
        }

        match fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<Config>(&text) {
                Ok(cfg) => {
                    debug!("Loaded config from {path}: {:?}", cfg);
                    cfg
                }
                Err(e) => {
                    warn!("Failed to parse config at {path}: {e}. Falling back to defaults.");
                    Config::default()
                }
            },
            Err(e) => {
                warn!("Failed to read config at {path}: {e}. Falling back to defaults.");
                Config::default()
            }
        }
    }
}

/// Full commented default config written on first start. Lists every field
/// the daemon understands with its default value.
fn default_config_template() -> String {
    r#"# sjnmusicd configuration
# Created automatically on first start. Delete or edit it freely.

# Require `Authorization: Bearer <token>` for requests from non-loopback peers.
auth_enabled = false
# Bearer token. Auto-generated at startup when empty and auth_enabled = true.
auth_token = ""

[server]
# Bind host. "127.0.0.1" = local only, "0.0.0.0" = expose on the network.
host = "127.0.0.1"
# HTTP port.
port = 14567

[logging]
# Log filter: trace, debug, info, warn, error.
level = "info"

[library]
# Directory where downloaded songs live. Default: ~/.sjn/music/songs.
# Uncomment to use a custom directory (absolute or relative to $HOME).
# music_dir = "/path/to/music"
# Maximum songs in the playback queue. 0 = unlimited.
max_queue_size = 0
# Repeat mode on daemon start: "off", "one" or "all".
default_repeat = "off"

[search]
# Jaro-Winkler score in [0.0, 1.0] below which fuzzy matches are rejected.
fuzzy_threshold = 0.65

[download]
# Default number of yt-dlp search candidates shown before a download.
search_count = 3

[metadata]
# Automatically recognize songs after import/download.
auto_recognize = true
# Write recognized metadata back into the audio file's tags.
write_tags = true
# AcoustID client API key (https://acoustid.org/new-application).
# Empty = recognition disabled.
acoustid_api_key = ""
# Minimum AcoustID score in [0, 1] accepted for automatic matching.
min_confidence = 0.7
# On several equally good candidates: "skip" (keep existing data) or "best".
multi_match_policy = "skip"
# Enrich AcoustID hits with MusicBrainz recording data.
use_musicbrainz = true
# HTTP User-Agent (MusicBrainz requires a meaningful one).
user_agent = "sjnmusicd/0.1 (https://github.com/sjnmusic)"
# MusicBrainz API endpoint.
musicbrainz_endpoint = "https://musicbrainz.org/ws/2/"
# AcoustID API endpoint.
acoustid_endpoint = "https://api.acoustid.org/v2/lookup"
# Days HTTP lookup results are cached. 0 = no cache reads.
cache_days = 30

[smart]
# Upcoming tracks Smart keeps in the rolling queue.
queue_size = 5
# Recently played tracks Smart tries not to repeat.
recent_window = 20
# Multiplier for listening events in the active Smart session.
session_weight = 8.0
# Utility added when a track is listened to completely.
complete_bonus = 1.0
# Utility subtracted when a track is skipped at position 0.
skip_penalty = 1.0
# Curve for the skip penalty: penalty * (1 - fraction) ^ skip_curve.
skip_curve = 1.5
# Bonus per log-scaled total play count.
repeat_bonus = 0.15
# Bonus for a track not played for recency_days.
recency_bonus = 0.3
# Days without play needed for the full recency bonus.
recency_days = 14.0
# Bonus for tracks that have never been played (exploration).
new_track_bonus = 0.4
# Half-life in days for decaying older listening events.
history_half_life_days = 30.0
# Constant added to every candidate weight so the selector explores.
exploration = 0.25
# Softmax temperature; lower = stronger score differences.
temperature = 2.0
"#
    .to_string()
}

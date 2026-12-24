use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use log::{debug, error, info, warn};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use strsim::jaro_winkler;

use crate::audio::{probe_duration_secs, AudioHandle};
use crate::config::SmartConfig;
use crate::paths::{song_path, song_path_with_ext, songs_dir};
use crate::remote;
use crate::smart::{self, ListeningEvent, SmartEngine};

/// Audio containers accepted by local-file import: what rodio 0.19 can decode
/// out of the box (mp3, flac, vorbis, wav) plus Opus through the native
/// `symphonia-opus` decoder. An import that registered an unplayable container
/// would just fail later in the audio thread, which is worse than rejecting it
/// up front.
const AUDIO_EXTS: [&str; 6] = ["mp3", "flac", "ogg", "oga", "opus", "wav"];

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Song {
    pub id: i64,
    pub name: String,
    pub path: String,
    /// Optional playback duration in seconds (filled in on download probe or
    /// before first play). `None` until the daemon has had a chance to look
    /// it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,

    // ---- MusicBrainz identifiers ------------------------------------
    #[serde(default)]
    pub musicbrainz_recording_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_release_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_release_group_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_artist_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_release_artist_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_work_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_track_id: Option<String>,

    // ---- AcoustID ---------------------------------------------------
    #[serde(default)]
    pub acoustid_id: Option<String>,
    #[serde(default)]
    pub acoustid_score: Option<f64>,
    #[serde(default)]
    pub acoustid_fingerprint: Option<String>,
    #[serde(default)]
    pub acoustid_last_checked_at: Option<i64>,

    // ---- General metadata -------------------------------------------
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
    pub songwriter: Option<String>,
    #[serde(default)]
    pub arranger: Option<String>,
    #[serde(default)]
    pub performer: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub original_release_date: Option<String>,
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
    pub genre: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub style: Option<String>,
    #[serde(default)]
    pub recording_location: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub isrc: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub catalog_number: Option<String>,
    #[serde(default)]
    pub barcode: Option<String>,
    #[serde(default)]
    pub release_type: Option<String>,
    #[serde(default)]
    pub release_country: Option<String>,
    #[serde(default)]
    pub bpm: Option<f64>,
    #[serde(default)]
    pub musical_key: Option<String>,

    // ---- Technical bookkeeping --------------------------------------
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

    // ---- Original source (never rewritten by metadata scans) --------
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

    // ---- User rating (1..5 stars, None = unrated) --------------------
    #[serde(default)]
    pub rating: Option<i64>,
}

impl Song {
    /// A song counts as "complete" when recognition succeeded and the two
    /// fields every consumer needs (title + artist) plus at least one
    /// service identifier are present. `scan` skips these rows.
    pub fn is_metadata_complete(&self) -> bool {
        let non_empty = |v: &Option<String>| {
            v.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false)
        };
        self.metadata_status.as_deref() == Some("recognized")
            && non_empty(&self.title)
            && non_empty(&self.artist)
            && (non_empty(&self.musicbrainz_recording_id) || non_empty(&self.acoustid_id))
    }
}

/// Map a `SELECT ... FROM songs` row (column-name based) into `Song`. Using
/// names instead of ordinals keeps every caller in sync as columns are
/// added by migrations.
pub(crate) fn song_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Song> {
    let s = |name: &str| row.get::<_, Option<String>>(name).unwrap_or(None);
    let i = |name: &str| row.get::<_, Option<i64>>(name).unwrap_or(None);
    let f = |name: &str| row.get::<_, Option<f64>>(name).unwrap_or(None);
    Ok(Song {
        id: row.get("id")?,
        name: row.get("name")?,
        path: row.get("path")?,
        duration_secs: f("duration_secs"),
        musicbrainz_recording_id: s("musicbrainz_recording_id"),
        musicbrainz_release_id: s("musicbrainz_release_id"),
        musicbrainz_release_group_id: s("musicbrainz_release_group_id"),
        musicbrainz_artist_id: s("musicbrainz_artist_id"),
        musicbrainz_release_artist_id: s("musicbrainz_release_artist_id"),
        musicbrainz_work_id: s("musicbrainz_work_id"),
        musicbrainz_track_id: s("musicbrainz_track_id"),
        acoustid_id: s("acoustid_id"),
        acoustid_score: f("acoustid_score"),
        acoustid_fingerprint: s("acoustid_fingerprint"),
        acoustid_last_checked_at: i("acoustid_last_checked_at"),
        title: s("title"),
        artist: s("artist"),
        album: s("album"),
        album_artist: s("album_artist"),
        composer: s("composer"),
        songwriter: s("songwriter"),
        arranger: s("arranger"),
        performer: s("performer"),
        release_date: s("release_date"),
        original_release_date: s("original_release_date"),
        release_year: i("release_year"),
        track_number: i("track_number"),
        track_total: i("track_total"),
        disc_number: i("disc_number"),
        disc_total: i("disc_total"),
        genre: s("genre"),
        tags: s("tags"),
        style: s("style"),
        recording_location: s("recording_location"),
        language: s("language"),
        isrc: s("isrc"),
        label: s("label"),
        catalog_number: s("catalog_number"),
        barcode: s("barcode"),
        release_type: s("release_type"),
        release_country: s("release_country"),
        bpm: f("bpm"),
        musical_key: s("musical_key"),
        metadata_source: s("metadata_source"),
        metadata_confidence: f("metadata_confidence"),
        metadata_last_updated_at: i("metadata_last_updated_at"),
        metadata_last_checked_at: i("metadata_last_checked_at"),
        metadata_status: s("metadata_status"),
        metadata_error: s("metadata_error"),
        source_type: s("source_type"),
        source_url: s("source_url"),
        source_path: s("source_path"),
        source_identifier: s("source_identifier"),
        source_title: s("source_title"),
        source_platform: s("source_platform"),
        source_created_at: i("source_created_at"),
        source_metadata: s("source_metadata"),
        rating: i("rating"),
    })
}

/// One row of the result set returned by `/search/yt`. Built directly from
/// `yt-dlp -j ytsearchN:QUERY` JSON lines, so field names match what the
/// GUI and the CLI consume. The GUI uses `thumbnail` to render cover art in
/// the picker; the CLI ignores unknown fields.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct YtCandidate {
    pub id: String,
    pub title: String,
    /// YouTube channel / uploader / artist — whichever yt-dlp fills in. The
    /// CLI displays this verbatim; the daemon never tries to canonicalise it.
    pub uploader: String,
    /// yt-dlp's reported duration in seconds. `0.0` when unknown (livestreams,
    /// shorts, etc.) so the CLI formatter still produces a sensible string.
    pub duration_secs: f64,
    pub url: String,
    /// yt-dlp's reported thumbnail URL (highest-resolution pick if `thumbnails`
    /// is a list of sizes). `None` when yt-dlp didn't include any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    /// yt-dlp's reported view count. `0.0` when unavailable. Used only by
    /// the ranking heuristics as a same-song popularity tie-breaker —
    /// never to compare popularity across different songs.
    #[serde(default)]
    pub view_count: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub songs: Vec<Song>,
}

/// Rule set of a smart (automatic) playlist. Every field is optional; an
/// empty rule set matches the whole library. Matching is evaluated against
/// the songs table plus accumulated history plays.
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
    /// Only songs whose last play is within the last N days.
    #[serde(default)]
    pub played_within_days: Option<i64>,
    /// Only songs not played in the last N days (never played counts as match).
    #[serde(default)]
    pub not_played_days: Option<i64>,
    #[serde(default)]
    pub min_plays: Option<i64>,
    #[serde(default)]
    pub max_plays: Option<i64>,
    /// Maximum number of songs (0 or absent = no limit).
    #[serde(default)]
    pub limit: Option<usize>,
    /// `name` (default), `rating`, `plays`, `last_played`, `year`, `random`.
    #[serde(default)]
    pub sort: Option<String>,
}

/// A smart playlist with its currently matching songs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SmartPlaylist {
    pub id: i64,
    pub name: String,
    pub rules: SmartPlaylistRules,
    pub song_count: usize,
    pub songs: Vec<Song>,
}

/// One album as returned by `/albums`: songs grouped by album + artist.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Album {
    pub name: String,
    pub artist: String,
    pub year: Option<i64>,
    pub song_count: usize,
    /// Song id to request `/songs/{id}/cover` for (the first track of the
    /// album; its folder may also hold a sidecar cover image).
    pub cover_song_id: i64,
    pub songs: Vec<Song>,
}

/// One file that `/import` could not take, with the reason. Returned next to
/// the successfully imported songs so a batch never fails as a whole.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportFailure {
    pub path: String,
    pub error: String,
}

/// Repeat behaviour: `Off` is the default; `One` re-queues the same track when
/// it ends; `All` reloads the latest snapshot of songs once the queue empties.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    Off,
    One,
    All,
}

impl Default for RepeatMode {
    fn default() -> Self {
        RepeatMode::Off
    }
}

impl RepeatMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "off" | "0" | "false" => Some(RepeatMode::Off),
            "one" | "1" | "single" => Some(RepeatMode::One),
            "all" | "loop" => Some(RepeatMode::All),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            RepeatMode::Off => "off",
            RepeatMode::One => "one",
            RepeatMode::All => "all",
        }
    }
}

/// One in-flight or completed yt-dlp job spawned by /init or /init/batch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadJob {
    pub id: i64,
    pub name: String,
    pub status: String, // "queued" | "running" | "done" | "failed"
    pub song_id: Option<i64>,
    pub error: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// Source URL or `ytsearch1:NAME` string the worker will pass to yt-dlp.
    /// Useful for debugging and for `/downloads` output once a picker is
    /// involved. `None` for legacy `/init` callers that pass only a name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// The in-memory mirror of the SQLite-backed state. Wrapped in a Mutex by
/// the daemon so HTTP request handlers and the playback loop can share it.
pub struct DaemonState {
    pub conn: Mutex<Connection>,
    /// Songs pending play, in order. The first element is the next to play.
    /// Invariant: `current` is never a member of `queue` — a song is moved
    /// out of the queue onto `current` (`promote_next`) exactly when the
    /// daemon hands it to the audio engine, and it is only ever put back
    /// (repeat-one) at its tail. All queue mutations go through the helpers
    /// below so the in-memory list and the DB stay in sync.
    pub queue: Vec<Song>,
    /// Currently playing song, if any. Always `Some` between the moment the
    /// tick promotes a queue entry and the moment that track ends, is
    /// skipped, or fails to load.
    pub current: Option<Song>,
    /// `Send + Sync` handle to the audio thread (which owns rodio's
    /// `OutputStream`, a `!Send` platform type). We never touch rodio
    /// directly from HTTP or the playback loop — we enqueue commands.
    pub audio_handle: Arc<AudioHandle>,
    /// User-selected repeat mode.
    pub repeat_mode: RepeatMode,
    /// Snapshot taken when entering repeat-all mode. When the queue drains in
    /// this mode we restore this snapshot so playback loops without the user
    /// having to refill the queue manually.
    pub cycle_snapshot: Vec<Song>,
    /// `Instant` at which the tick last promoted a song from the queue to
    /// `current` (i.e. sent it to the audio engine). The tick's grace window
    /// is measured from this moment; it is `None` whenever nothing has been
    /// promoted yet or playback was stopped/skipped.
    pub promoted_at: Option<Instant>,
    /// Last non-zero playback position observed by the tick while a song
    /// was playing. The audio engine clears its clock the instant a track
    /// ends, so the tick snapshots `elapsed_secs` every tick and uses the
    /// remembered value for the end-of-track history row.
    pub last_elapsed_secs: f64,
    /// In-flight and recently completed download jobs.
    pub download_jobs: Mutex<HashMap<i64, DownloadJob>>,
    pub next_job_id: AtomicI64,
    /// Fuzzy match threshold; configurable so users can tune strictness.
    pub fuzzy_threshold: f64,
    /// 0 means unlimited.
    pub max_queue_size: usize,
    /// Default number of yt-dlp candidates to return from `/search/yt` when
    /// the caller doesn't specify `?limit=N`. Used by the CLI's interactive
    /// picker.
    pub search_count: usize,
    /// Adaptive Smart playback engine. Exactly one instance exists per
    /// daemon, so both CLI and GUI share the same queue management and
    /// preference model.
    pub smart: SmartEngine,
    /// Session id used for listening events when Smart is not active.
    pub daemon_session_id: String,
}

impl DaemonState {
    pub fn new(
        conn: Connection,
        fuzzy_threshold: f64,
        max_queue_size: usize,
        repeat_mode: RepeatMode,
        audio_handle: Arc<AudioHandle>,
        search_count: usize,
        smart_cfg: SmartConfig,
    ) -> Self {
        let queue = Self::load_queue_from_db(&conn);
        info!("Restored queue with {} song(s) from DB", queue.len());
        let now = unix_secs();
        let events = smart::load_events(&conn);
        let mut smart = SmartEngine::new(smart_cfg);
        smart.load_events(&events, now);
        info!("Loaded {} listening event(s) for Smart preferences", events.len());
        Self {
            conn: Mutex::new(conn),
            queue,
            current: None,
            audio_handle,
            repeat_mode,
            cycle_snapshot: Vec::new(),
            promoted_at: None,
            last_elapsed_secs: 0.0,
            download_jobs: Mutex::new(HashMap::new()),
            next_job_id: AtomicI64::new(1),
            fuzzy_threshold,
            max_queue_size,
            search_count,
            smart,
            daemon_session_id: format!("session-{}-{}", now, unix_nanos()),
        }
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        match self.conn.lock() {
            Ok(g) => g,
            Err(p) => {
                warn!("DB mutex was poisoned, recovering");
                p.into_inner()
            }
        }
    }

    // ------------------------------------------------------------------
    // DB -> memory helpers
    // ------------------------------------------------------------------

    fn load_queue_from_db(conn: &Connection) -> Vec<Song> {
        let mut stmt = match conn.prepare(
            "SELECT s.*
             FROM queue q JOIN songs s ON s.id = q.song_id
             ORDER BY q.position ASC",
        ) {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to prepare queue load: {e}");
                return Vec::new();
            }
        };

        stmt.query_map([], song_from_row)
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// All songs sorted by name (used internally and by `/songs`).
    pub fn all_songs(&self) -> Vec<Song> {
        Self::list_songs(&self.lock_conn(), None, None, None)
    }

    /// Used by `/songs?q=...&min_rating=...&sort=...` to filter without a
    /// separate search round-trip.
    /// One song by id, or `None` when the id is unknown.
    pub fn song_by_id(&self, id: i64) -> Option<Song> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT * FROM songs WHERE id = ?1",
            params![id],
            song_from_row,
        )
        .ok()
    }

    /// Group the whole library into albums (album + album artist). Missing
    /// tags fall back to "Unknown Album" / "Unknown Artist" so every song
    /// stays reachable in the album view.
    pub fn group_albums(&self) -> Vec<Album> {
        use std::collections::BTreeMap;
        let songs = self.all_songs();
        let mut groups: BTreeMap<(String, String), Vec<Song>> = BTreeMap::new();
        for s in songs {
            let album = s
                .album
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or("Unknown Album")
                .to_string();
            let artist = s
                .album_artist
                .as_deref()
                .or(s.artist.as_deref())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or("Unknown Artist")
                .to_string();
            groups
                .entry((artist.to_lowercase(), album.to_lowercase()))
                .or_default()
                .push(s);
        }
        let mut albums: Vec<Album> = groups
            .into_values()
            .map(|mut tracks| {
                tracks.sort_by(|a, b| {
                    let ka = (a.disc_number.unwrap_or(1), a.track_number.unwrap_or(0));
                    let kb = (b.disc_number.unwrap_or(1), b.track_number.unwrap_or(0));
                    ka.cmp(&kb).then_with(|| a.name.cmp(&b.name))
                });
                let first = &tracks[0];
                let name = first
                    .album
                    .clone()
                    .unwrap_or_else(|| "Unknown Album".to_string());
                let artist = first
                    .album_artist
                    .clone()
                    .or_else(|| first.artist.clone())
                    .unwrap_or_else(|| "Unknown Artist".to_string());
                let year = tracks.iter().find_map(|s| s.release_year);
                Album {
                    name,
                    artist,
                    year,
                    song_count: tracks.len(),
                    cover_song_id: first.id,
                    songs: tracks,
                }
            })
            .collect();
        albums.sort_by(|a, b| {
            a.artist
                .to_lowercase()
                .cmp(&b.artist.to_lowercase())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        albums
    }

    pub fn list_songs_filtered(
        &self,
        q: Option<&str>,
        min_rating: Option<i64>,
        sort: Option<&str>,
    ) -> Vec<Song> {
        let pattern = q.map(|q| {
            // Escape `%`, `_`, and `\` so users can search for those literally.
            q.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        });
        Self::list_songs(&self.lock_conn(), pattern.as_deref(), min_rating, sort)
    }

    fn list_songs(
        conn: &Connection,
        filter: Option<&str>,
        min_rating: Option<i64>,
        sort: Option<&str>,
    ) -> Vec<Song> {
        let order = match sort.unwrap_or("name").trim().to_lowercase().as_str() {
            "rating" => "rating IS NULL, rating DESC, name COLLATE NOCASE",
            "artist" => "artist IS NULL, artist COLLATE NOCASE, album COLLATE NOCASE, track_number",
            "album" => "album IS NULL, album COLLATE NOCASE, disc_number, track_number, name COLLATE NOCASE",
            "year" | "release_year" => "release_year IS NULL, release_year DESC, name COLLATE NOCASE",
            "duration" | "duration_secs" => "duration_secs IS NULL, duration_secs DESC, name COLLATE NOCASE",
            _ => "name COLLATE NOCASE",
        };
        let mut clauses: Vec<String> = Vec::new();
        let mut string_args: Vec<String> = Vec::new();
        let mut int_args: Vec<i64> = Vec::new();
        if let Some(f) = filter {
            clauses.push("name LIKE ? ESCAPE '\\'".to_string());
            string_args.push(format!("%{f}%"));
        }
        if let Some(min) = min_rating {
            clauses.push("rating >= ?".to_string());
            int_args.push(min);
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let sql = format!("SELECT * FROM songs{where_sql} ORDER BY {order}");
        let mut stmt = match conn.prepare(&sql) {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to list songs: {e}");
                return Vec::new();
            }
        };

        let mut param_values: Vec<rusqlite::types::Value> = Vec::new();
        for s in &string_args {
            param_values.push(rusqlite::types::Value::Text(s.clone()));
        }
        for i in &int_args {
            param_values.push(rusqlite::types::Value::Integer(*i));
        }
        let mapped = stmt.query_map(rusqlite::params_from_iter(param_values), song_from_row);
        mapped
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Set (or clear, with `rating = 0`) the star rating of one song. The
    /// in-memory queue/current/cycle copies are updated too, so the next
    /// playback does not show a stale rating.
    pub fn set_rating(
        &mut self,
        song_id: Option<i64>,
        query: Option<&str>,
        rating: i64,
    ) -> Result<Song, String> {
        if !(0..=5).contains(&rating) {
            return Err(format!("rating must be between 0 and 5, got {rating}"));
        }
        let id = match song_id {
            Some(id) => id,
            None => {
                let q = query.ok_or_else(|| "missing song_id or query".to_string())?;
                self.search(q)
                    .ok_or_else(|| format!("song not found: {q}"))?
                    .id
            }
        };
        let stored: Option<i64> = if rating == 0 { None } else { Some(rating) };
        {
            let conn = self.lock_conn();
            let affected = conn
                .execute(
                    "UPDATE songs SET rating = ?1 WHERE id = ?2",
                    params![stored, id],
                )
                .map_err(|e| e.to_string())?;
            if affected == 0 {
                return Err(format!("song not found: {id}"));
            }
        }
        let update = |s: &mut Song| {
            if s.id == id {
                s.rating = stored;
            }
        };
        for s in self.queue.iter_mut() {
            update(s);
        }
        for s in self.cycle_snapshot.iter_mut() {
            update(s);
        }
        if let Some(cur) = self.current.as_mut() {
            update(cur);
        }
        let song = {
            let conn = self.lock_conn();
            conn.query_row(
                "SELECT * FROM songs WHERE id = ?1",
                params![id],
                song_from_row,
            )
            .map_err(|e| format!("could not read back song {id}: {e}"))?
        };
        info!("Rating for {} (id={id}) set to {}", song.name, rating);
        Ok(song)
    }

    fn insert_song(conn: &Connection, name: &str, path: &str) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT OR IGNORE INTO songs (name, path) VALUES (?1, ?2)",
            params![name, path],
        )?;
        let id: i64 = conn.query_row(
            "SELECT id FROM songs WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    fn update_duration_secs(
        conn: &Connection,
        song_id: i64,
        duration_secs: f64,
    ) -> rusqlite::Result<()> {
        conn.execute(
            "UPDATE songs SET duration_secs = ?1 WHERE id = ?2",
            params![duration_secs, song_id],
        )?;
        Ok(())
    }

    fn queue_append_db(conn: &Connection, song_id: i64) -> rusqlite::Result<()> {
        let next: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM queue",
                [],
                |row| row.get(0),
            )
            .unwrap_or(1);
        conn.execute(
            "INSERT INTO queue (position, song_id) VALUES (?1, ?2)",
            params![next, song_id],
        )?;
        Ok(())
    }

    fn queue_clear_db(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute("DELETE FROM queue", [])?;
        Ok(())
    }

    fn playlist_append_db(
        conn: &Connection,
        playlist_id: i64,
        song_id: i64,
    ) -> rusqlite::Result<()> {
        let next: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM playlist_songs WHERE playlist_id = ?1",
                params![playlist_id],
                |row| row.get(0),
            )
            .unwrap_or(1);
        conn.execute(
            "INSERT INTO playlist_songs (playlist_id, position, song_id) VALUES (?1, ?2, ?3)",
            params![playlist_id, next, song_id],
        )?;
        Ok(())
    }

    fn persist_queue(&self) -> Result<(), String> {
        let conn = self.lock_conn();
        Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
        for s in &self.queue {
            Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn new_listening_event(
        &self,
        song: &Song,
        listened_secs: f64,
        duration_hint: Option<f64>,
        completed: bool,
        skipped: bool,
    ) -> ListeningEvent {
        let session_id = if self.smart.active {
            self.smart
                .session_id
                .clone()
                .unwrap_or_else(|| self.daemon_session_id.clone())
        } else {
            self.daemon_session_id.clone()
        };
        let duration = song
            .duration_secs
            .filter(|d| *d > 0.0)
            .or_else(|| duration_hint.filter(|d| *d > 0.0))
            .unwrap_or(0.0);
        let listened = listened_secs.max(0.0);
        ListeningEvent {
            song_id: song.id,
            timestamp: unix_secs(),
            session_id,
            listened_secs: listened,
            track_duration_secs: duration,
            percentage_listened: smart::compute_percentage(listened, duration, completed),
            completed,
            skipped,
            skip_position_secs: if skipped { Some(listened) } else { None },
        }
    }

    /// Persist one listening event in the existing history table and update
    /// the in-memory Smart preference cache immediately.
    pub fn record_listening_event(&mut self, event: ListeningEvent) {
        {
            let conn = self.lock_conn();
            if let Err(e) = smart::write_event(&conn, &event) {
                warn!(
                    "failed to write listening event for song {}: {e}",
                    event.song_id
                );
            }
        }
        let now = unix_secs();
        self.smart.apply_event(&event, now);
    }

    /// Record a natural track completion, then replenish the Smart queue if
    /// Smart is active.
    pub fn record_finished_track(&mut self, song: &Song) {
        let snap = self.audio_handle.snapshot();
        let listened = if self.last_elapsed_secs > 0.0 {
            self.last_elapsed_secs
        } else {
            snap.elapsed_secs()
        };
        let duration_hint = snap.duration_secs.filter(|d| *d > 0.0);
        let event = self.new_listening_event(song, listened, duration_hint, true, false);
        self.record_listening_event(event);
        if self.smart.active {
            self.smart_refill();
        }
    }

    /// Recompute/refill the rolling Smart queue without blocking playback.
    /// Keeps the queue free of duplicates and fills to `queue_size` whenever
    /// enough eligible tracks are available.
    pub fn smart_refill(&mut self) {
        if !self.smart.active {
            return;
        }
        let songs = self.all_songs();
        if songs.is_empty() {
            return;
        }
        let current_id = self.current.as_ref().map(|s| s.id);
        let before: Vec<i64> = self.queue.iter().map(|s| s.id).collect();
        let mut updated = self.queue.clone();
        let mut rng = rand::thread_rng();
        self.smart
            .fill_queue(&songs, &mut updated, current_id, &mut rng);
        let after: Vec<i64> = updated.iter().map(|s| s.id).collect();
        if before != after {
            self.queue = updated;
            if let Err(e) = self.persist_queue() {
                warn!("failed to persist Smart queue: {e}");
            }
            self.cycle_snapshot = self.queue.clone();
        }
    }

    /// Activate Smart mode: start a new session and build the initial rolling
    /// queue of `queue_size` tracks.
    pub fn start_smart(&mut self) -> Result<SmartStatus, String> {
        let songs = self.all_songs();
        if songs.is_empty() {
            return Err("library is empty".to_string());
        }
        if !self.smart.active {
            let sid = format!("smart-{}-{}", unix_secs(), unix_nanos());
            self.smart.start_session(sid);
            self.queue.clear();
            let current_id = self.current.as_ref().map(|s| s.id);
            let mut rng = rand::thread_rng();
            self.smart
                .fill_queue(&songs, &mut self.queue, current_id, &mut rng);
            self.persist_queue()?;
            self.cycle_snapshot = self.queue.clone();
            info!(
                "Smart mode started: {} upcoming track(s)",
                self.queue.len()
            );
        } else {
            self.smart_refill();
        }
        Ok(self.smart_status())
    }

    /// Stop Smart mode cleanly. The learned preferences are kept and the
    /// current queue is left in place for normal playback.
    pub fn stop_smart(&mut self) -> SmartStatus {
        self.deactivate_smart();
        self.smart_status()
    }

    fn deactivate_smart(&mut self) {
        if self.smart.active {
            self.smart.stop_session();
            info!("Smart mode stopped (playback mode changed)");
        }
    }

    /// Every song with its evaluated Smart preference score (how much Smart
    /// likes it), highest first. Uses the same score Smart playback uses to
    /// weight tracks, so this is the already-evaluated result rather than raw
    /// play/skip counts.
    pub fn smart_scores(&self) -> Vec<SongScore> {
        let now = unix_secs();
        let mut rows: Vec<SongScore> = self
            .all_songs()
            .into_iter()
            .map(|s| {
                let st = self.smart.stats.get(&s.id);
                SongScore {
                    score: self.smart.score(s.id, now),
                    id: s.id,
                    name: s.name,
                    artist: s.artist,
                    album: s.album,
                    rating: s.rating,
                    plays: st.map(|x| x.plays).unwrap_or(0),
                    completed_plays: st.map(|x| x.completed_plays).unwrap_or(0),
                    skips: st.map(|x| x.skips).unwrap_or(0),
                    last_played_at: st.and_then(|x| x.last_played_at),
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        rows
    }

    pub fn smart_status(&self) -> SmartStatus {
        SmartStatus {
            active: self.smart.active,
            mode: if self.smart.active {
                "smart".to_string()
            } else {
                "normal".to_string()
            },
            session_id: self.smart.session_id.clone(),
            current: self.current.clone(),
            queue: self.queue.clone(),
            queue_size: self.smart.cfg.queue_size,
            recent_played: self
                .smart
                .recent_played
                .iter()
                .take(self.smart.cfg.recent_window)
                .copied()
                .collect(),
        }
    }

    // ------------------------------------------------------------------
    // Public API used by both HTTP server and playback loop
    // ------------------------------------------------------------------

    /// Best single match. Exact (case-insensitive) wins, then Jaro-Winkler
    /// above threshold.
    pub fn search(&self, query: &str) -> Option<Song> {
        let q = query.to_lowercase();
        let songs = self.all_songs();

        if let Some(s) = songs.iter().find(|s| s.name.to_lowercase() == q) {
            debug!("Exact DB match: {} (id={})", s.name, s.id);
            return Some(s.clone());
        }

        let best = songs
            .iter()
            .map(|s| (s.clone(), jaro_winkler(&s.name.to_lowercase(), &q)))
            .filter(|(_, score)| *score > self.fuzzy_threshold)
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

        if let Some((song, score)) = best {
            debug!("Fuzzy DB match: {} (score={:.3})", song.name, score);
            return Some(song);
        }

        warn!("No DB match for query: {query}");
        None
    }

    /// All matches above the fuzzy threshold, sorted by score descending.
    pub fn search_all(&self, query: &str) -> Vec<Song> {
        let q = query.to_lowercase();
        let songs = self.all_songs();
        let mut scored: Vec<(Song, f64)> = Vec::new();

        for s in songs.iter() {
            let s_lower = s.name.to_lowercase();
            if s_lower == q {
                scored.retain(|x| x.0.id != s.id);
                scored.insert(0, (s.clone(), 1.0));
            } else {
                let sc = jaro_winkler(&s_lower, &q);
                if sc > self.fuzzy_threshold {
                    scored.push((s.clone(), sc));
                }
            }
        }
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.into_iter().map(|(s, _)| s).collect()
    }

    /// Queue `query` at the head: it plays immediately when the engine is
    /// idle, otherwise right after the song that is currently playing. The
    /// previous queue order is kept behind it — nothing the user queued
    /// gets thrown away by a `/play`.
    pub fn play(&mut self, query: &str) -> Result<Song, String> {
        self.deactivate_smart();
        let song = self
            .search(query)
            .ok_or_else(|| format!("song not found: {query}"))?;
        self.queue.insert(0, song.clone());
        // DB writes scoped so the lock guard drops before we mutate
        // `cycle_snapshot` (which would otherwise re-borrow `self`).
        {
            let conn = self.lock_conn();
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &self.queue {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
        }
        self.cycle_snapshot = self.queue.clone();
        info!("Play: {} (id={})", song.name, song.id);
        Ok(song)
    }

    /// Append a song to the end of the queue. Honours `max_queue_size`.
    pub fn add(&mut self, query: &str) -> Result<Song, String> {
        self.deactivate_smart();
        if self.max_queue_size > 0 && self.queue.len() >= self.max_queue_size {
            return Err(format!(
                "queue full ({} of {})",
                self.queue.len(),
                self.max_queue_size
            ));
        }
        let song = self
            .search(query)
            .ok_or_else(|| format!("song not found: {query}"))?;
        self.queue.push(song.clone());
        Self::queue_append_db(&self.lock_conn(), song.id).map_err(|e| e.to_string())?;
        // Keep the repeat-all cycle in sync with what the user queued.
        if self.repeat_mode == RepeatMode::All {
            self.cycle_snapshot.push(song.clone());
        }
        info!("Added to queue: {} (id={})", song.name, song.id);
        Ok(song)
    }

    /// Delete a song from the DB, filesystem, and any queue entries.
    pub fn delete(&mut self, query: &str) -> Result<Song, String> {
        let song = self
            .search(query)
            .ok_or_else(|| format!("song not found: {query}"))?;

        {
            let conn = self.lock_conn();
            conn.execute("DELETE FROM songs WHERE id = ?1", params![song.id])
                .map_err(|e| e.to_string())?;
        }

        if let Err(e) = std::fs::remove_file(&song.path) {
            warn!("Could not delete file {}: {e}", song.path);
        }
        self.queue.retain(|s| s.id != song.id);
        if self
            .current
            .as_ref()
            .map(|c| c.id == song.id)
            .unwrap_or(false)
        {
            self.current = None;
        }
        if self.smart.active {
            self.smart_refill();
        }
        info!("Deleted song {} (id={})", song.name, song.id);
        Ok(song)
    }

    /// Replace the queue with a shuffled copy of the entire library.
    ///
    /// Mirrors `/playlists/{name}/play`: clear the queue, re-insert in
    /// random order, persist to the DB, and refresh `cycle_snapshot` so
    /// `RepeatMode::All` keeps looping over the same shuffle. The daemon
    /// tick loop picks up the new head of queue and starts playback
    /// automatically once the audio engine is idle (same model as
    /// `/play`); calling `play_all_random` while a song is playing only
    /// queues the rest of the library behind the current track.
    ///
    /// Returns the number of songs queued. An empty library surfaces
    /// `"library is empty"` to the HTTP layer so the GUI/CLI can render
    /// a useful toast instead of silently doing nothing.
    pub fn play_all_random(&mut self) -> Result<usize, String> {
        self.deactivate_smart();
        let mut shuffled = self.all_songs();
        if shuffled.is_empty() {
            return Err("library is empty".to_string());
        }
        use rand::seq::SliceRandom;
        shuffled.shuffle(&mut rand::thread_rng());
        {
            let conn = self.lock_conn();
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &shuffled {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
        }
        let len = shuffled.len();
        self.queue = shuffled;
        self.cycle_snapshot = self.queue.clone();
        info!("Play-all: queued {len} songs in random order");
        Ok(len)
    }

    /// In-place shuffle of the current queue.
    pub fn shuffle_queue(&mut self) -> Result<(), String> {
        self.deactivate_smart();
        if self.queue.len() < 2 {
            return Ok(());
        }
        use rand::seq::SliceRandom;
        let mut rng = rand::thread_rng();
        self.queue.shuffle(&mut rng);
        {
            let conn = self.lock_conn();
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &self.queue {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
        }
        // Keep cycle_snapshot in sync so a later repeat-all still loops over
        // something sensible.
        self.cycle_snapshot = self.queue.clone();
        info!("Queue shuffled ({} songs)", self.queue.len());
        Ok(())
    }

    // ------------------------------------------------------------------
    // Downloads (synchronous helper used by worker thread)
    // ------------------------------------------------------------------

    /// Synchronous yt-dlp + DB insert. Runs in a worker thread spawned by
    /// `init_async` and does NOT hold the daemon state mutex for the
    /// blocking subprocess call.
    ///
    /// `name` is the canonical display/storage name; the file on disk is
    /// derived from it via `paths::song_path`. `source` is the literal
    /// argument handed to `yt-dlp` — either an explicit URL the user picked
    /// from the search picker, or a `ytsearch1:NAME` expression for the
    /// legacy auto-pick path.
    ///
    /// Lives as an associated function (not an `&self` method) so callers
    /// literally cannot keep the state mutex locked while `yt-dlp` runs.
    /// Earlier revisions used `&self` here and were invoked as
    /// `state.lock().unwrap().init_sync(...)`, which held the mutex for
    /// the entire subprocess and froze every HTTP request (including the
    /// GUI's `/now-playing` and `/downloads` polls and any subsequent
    /// `/init` calls) until the download finished.
    pub fn init_sync(
        state: &Arc<Mutex<DaemonState>>,
        name: &str,
        source: &str,
    ) -> Result<Song, String> {
        // A plain audio-file URL is downloaded/validated directly; yt-dlp is
        // for video pages and `ytsearch` expressions. Video pages picked by
        // the search UI are also `http(s)://` URLs (e.g. YouTube watch
        // links), so a URL only takes the direct path when it has a
        // supported audio extension or the server reports an audio type.
        if remote::is_http_url(source)
            && (remote::audio_extension_from_url(source).is_some()
                || remote::probe_audio_url(source).is_ok())
        {
            return Self::init_remote_sync(state, name, source);
        }
        let path = song_path(name);
        debug!("yt-dlp target path: {path} | source: {source}");

        // yt-dlp runs lock-free — the state mutex is NOT held during the
        // blocking subprocess, so the HTTP server keeps serving other
        // routes (downloads polling, search, play, …) while a song
        // downloads in the background.
        let output = std::process::Command::new("yt-dlp")
            .args(["-x", "--audio-format", "mp3", "-o", &path, source])
            .output();

        match output {
            Ok(out) => {
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    error!("yt-dlp failed for {name}: {stderr}");
                    return Err(format!("yt-dlp failed: {stderr}"));
                }
                info!("yt-dlp finished for {name}");
            }
            Err(e) => {
                error!("yt-dlp not available: {e}");
                return Err(format!("yt-dlp unavailable: {e}"));
            }
        }

        if !std::path::Path::new(&path).exists() {
            error!("yt-dlp finished for {name} but file missing: {path}");
            return Err(format!("download finished but file missing: {path}"));
        }

        // Resolve the original YouTube source BEFORE taking the state lock
        // (the ytsearch fallback shells out to yt-dlp). An explicit URL is
        // used verbatim; a `ytsearchN:` source is resolved once more so the
        // stored URL/ID describe the actual video that was downloaded.
        let (src_url, src_id, src_title) = youtube_source_info(source);
        let duration = probe_duration_secs(&path);

        // Acquire the state lock only briefly, for the DB inserts. The
        // lock is never held across the `yt-dlp` call above. `.unwrap()`
        // matches the rest of `state.rs`/`daemon.rs` and a poisoning
        // here would mean the daemon is already unrecoverable.
        let daemon = state.lock().unwrap();
        let conn = daemon.lock_conn();
        let id = Self::insert_song(&conn, name, &path).map_err(|e| e.to_string())?;
        if let Some(secs) = duration {
            if let Err(e) = Self::update_duration_secs(&conn, id, secs) {
                warn!("Could not update duration_secs for {name}: {e}");
            }
            info!("Registered song {name} (id={id}, {secs:.1}s) at {path}");
        } else {
            info!("Registered song {name} (id={id}) at {path}");
        }

        let now = unix_secs();
        let source_metadata = serde_json::json!({
            "requested_source": source,
            "downloaded_at": now,
        })
        .to_string();
        if let Err(e) = conn.execute(
            "UPDATE songs SET
                 source_type       = 'youtube',
                 source_platform   = 'youtube',
                 source_url        = ?1,
                 source_identifier = ?2,
                 source_title      = ?3,
                 source_path       = NULL,
                 source_created_at = ?4,
                 source_metadata   = ?5
             WHERE id = ?6 AND (source_type IS NULL OR source_type = '')",
            params![
                src_url,
                src_id,
                src_title.unwrap_or_else(|| name.to_string()),
                now,
                source_metadata,
                id
            ],
        ) {
            warn!("Could not record YouTube source for {name}: {e}");
        }

        Ok(Song {
            id,
            name: name.to_string(),
            path,
            duration_secs: duration,
            source_type: Some("youtube".to_string()),
            source_platform: Some("youtube".to_string()),
            source_url: src_url,
            source_identifier: src_id,
            source_created_at: Some(now),
            ..Song::default()
        })
    }

    /// Direct audio-file URL: probe, download, validate, then register with
    /// the URL as permanent source. Re-initialising the same URL returns the
    /// existing row instead of downloading a duplicate.
    fn init_remote_sync(
        state: &Arc<Mutex<DaemonState>>,
        name: &str,
        url: &str,
    ) -> Result<Song, String> {
        {
            let daemon = state.lock().unwrap();
            let conn = daemon.lock_conn();
            if let Some(existing) = conn
                .query_row(
                    "SELECT * FROM songs WHERE source_url = ?1 LIMIT 1",
                    params![url],
                    song_from_row,
                )
                .optional()
                .map_err(|e| e.to_string())?
            {
                info!(
                    "URL {} already imported as {} (id={})",
                    url, existing.name, existing.id
                );
                return Ok(existing);
            }
        }

        // Validate the link before touching the library directory.
        let audio = remote::probe_audio_url(url)?;
        let temp = songs_dir().join(format!(
            ".incoming-{}-{}.{}",
            std::process::id(),
            unix_nanos(),
            audio.extension
        ));
        if let Err(e) = remote::download_to(url, &temp) {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        if let Err(e) = remote::validate_audio_file(&temp) {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        let duration = probe_duration_secs(temp.to_string_lossy().as_ref());

        let result = (|| -> Result<Song, String> {
            let daemon = state.lock().unwrap();
            let conn = daemon.lock_conn();
            let display = Self::unique_name(&conn, name, &audio.extension);
            let dest = song_path_with_ext(&display, &audio.extension);
            if let Some(parent) = std::path::Path::new(&dest).parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::rename(&temp, &dest)
                .map_err(|e| format!("move download into library: {e}"))?;
            let id = match Self::insert_song(&conn, &display, &dest) {
                Ok(id) => id,
                Err(e) => {
                    let _ = std::fs::remove_file(&dest);
                    return Err(e.to_string());
                }
            };
            if let Some(secs) = duration {
                if let Err(e) = Self::update_duration_secs(&conn, id, secs) {
                    warn!("Could not update duration_secs for {display}: {e}");
                }
            }

            let content_hash = sha256_file(std::path::Path::new(&dest));
            let now = unix_secs();
            let platform = audio.host.clone();
            let source_metadata = serde_json::json!({
                "requested_url": url,
                "content_type": audio.content_type.clone(),
                "content_length": audio.content_length,
                "original_filename": audio.filename.clone(),
                "downloaded_at": now,
            })
            .to_string();
            if let Err(e) = conn.execute(
                "UPDATE songs SET
                     content_hash      = ?1,
                     source_type       = 'url',
                     source_platform   = ?2,
                     source_url        = ?3,
                     source_identifier = ?4,
                     source_title      = ?5,
                     source_path       = NULL,
                     source_created_at = ?6,
                     source_metadata   = ?7
                 WHERE id = ?8 AND (source_type IS NULL OR source_type = '')",
                params![
                    content_hash,
                    platform,
                    url,
                    audio.filename.clone(),
                    display.clone(),
                    now,
                    source_metadata.clone(),
                    id
                ],
            ) {
                warn!("Could not record URL source for {display}: {e}");
            }

            info!("Downloaded URL {url} as {display} (id={id}) at {dest}");
            Ok(Song {
                id,
                name: display,
                path: dest,
                duration_secs: duration,
                source_type: Some("url".to_string()),
                source_platform: audio.host,
                source_url: Some(url.to_string()),
                source_identifier: audio.filename,
                source_title: Some(name.to_string()),
                source_created_at: Some(now),
                source_metadata: Some(source_metadata),
                ..Song::default()
            })
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    // ------------------------------------------------------------------
    // Local file import
    // ------------------------------------------------------------------

    /// Import a file that already exists on this machine into the library.
    ///
    /// The file is copied into the library directory (the same place yt-dlp
    /// downloads land) so `delete` removes it from disk just like a download,
    /// and it is registered under its file stem. Name collisions get a
    /// ` (2)`, ` (3)`, … suffix instead of overwriting anything.
    ///
    /// The copy happens while the caller holds the state mutex; imports are
    /// local files (a few MB), so this is far cheaper than a yt-dlp download
    /// and never blocks on the network.
    pub fn import_file(&mut self, src: &str) -> Result<Song, String> {
        let src_path = std::path::PathBuf::from(src);
        let meta = std::fs::metadata(&src_path).map_err(|e| format!("cannot read {src}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("not a file: {src}"));
        }

        let ext = src_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !AUDIO_EXTS.contains(&ext.as_str()) {
            return Err(format!(
                "unsupported audio format '.{ext}' (supported: {})",
                AUDIO_EXTS.join(", ")
            ));
        }

        let stem = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("import");

        // The original location is recorded BEFORE any copy/move so it can
        // never be confused with the managed library path later.
        let canonical_src = std::fs::canonicalize(&src_path)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| src.to_string());
        let content_hash = sha256_file(&src_path);

        // Duplicate detection: re-importing the same content or the same
        // original path returns the existing row, so its source
        // association is never replaced by a second import.
        {
            let conn = self.lock_conn();
            if let Some(existing) = find_import_duplicate(
                &conn,
                &canonical_src,
                content_hash.as_deref(),
            ) {
                info!(
                    "Re-import of {src} matches existing song {} (id={}); keeping its source",
                    existing.name, existing.id
                );
                return Ok(existing);
            }
        }

        let name = self.unique_song_name(stem, &ext);
        let dest = song_path_with_ext(&name, &ext);

        // Re-importing a file that already sits at the destination would
        // make `fs::copy` truncate the source it is reading from.
        let same_file = std::fs::canonicalize(&src_path).ok()
            == std::fs::canonicalize(&dest).ok();
        if !same_file {
            if let Some(parent) = std::path::Path::new(&dest).parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::copy(&src_path, &dest)
                .map_err(|e| format!("failed to copy to {dest}: {e}"))?;
        }

        let conn = self.lock_conn();
        let id = Self::insert_song(&conn, &name, &dest).map_err(|e| e.to_string())?;
        let duration_secs = probe_duration_secs(&dest);
        if let Some(secs) = duration_secs {
            if let Err(e) = Self::update_duration_secs(&conn, id, secs) {
                warn!("Could not update duration_secs for {name}: {e}");
            }
        }
        let now = unix_secs();
        let source_metadata = serde_json::json!({
            "original_filename": src_path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
            "imported_at": now,
        })
        .to_string();
        if let Err(e) = conn.execute(
            "UPDATE songs SET
                 content_hash  = ?1,
                 source_type   = 'local_file',
                 source_path   = ?2,
                 source_created_at = ?3,
                 source_metadata   = ?4
             WHERE id = ?5 AND (source_type IS NULL OR source_type = '')",
            params![content_hash, canonical_src, now, source_metadata, id],
        ) {
            warn!("Could not record local source for {name}: {e}");
        }
        drop(conn);

        info!("Imported {src} as {name} (id={id}) at {dest}");
        Ok(Song {
            id,
            name,
            path: dest,
            duration_secs,
            source_type: Some("local_file".to_string()),
            source_path: Some(canonical_src),
            source_created_at: Some(now),
            ..Song::default()
        })
    }

    /// Register a file that a remote client uploaded to `temp`.
    ///
    /// `filename` is the client's original name: its extension decides the
    /// stored container, its stem is the fallback song name, and embedded
    /// tags become the row's initial metadata. The bytes are parsed as
    /// audio before anything enters the library, so a renamed HTML page or
    /// a truncated transfer is rejected. The temp file is consumed on
    /// success and left alone on failure, so the caller can clean it up.
    pub fn import_uploaded(
        &mut self,
        temp: &std::path::Path,
        filename: &str,
    ) -> Result<Song, String> {
        let src_name = std::path::Path::new(filename);
        let ext = src_name
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .unwrap_or_default();
        if !AUDIO_EXTS.contains(&ext.as_str()) {
            return Err(format!(
                "unsupported audio format '.{ext}' (supported: {})",
                AUDIO_EXTS.join(", ")
            ));
        }

        let meta = std::fs::metadata(temp).map_err(|e| format!("cannot read upload: {e}"))?;
        if !meta.is_file() {
            return Err("upload is not a file".to_string());
        }
        if meta.len() < 128 {
            return Err("uploaded file is too small to be audio".to_string());
        }
        lofty::read_from_path(temp)
            .map_err(|e| format!("uploaded file is not a valid audio file: {e}"))?;

        let tags = crate::metadata::read_file_tags(&temp.to_string_lossy()).unwrap_or_default();
        let file_stem = src_name
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("import");
        let base_name = tags
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(file_stem);

        let content_hash = sha256_file(temp);
        {
            let conn = self.lock_conn();
            if let Some(hash) = content_hash.as_deref() {
                if let Some(existing) = find_import_duplicate(&conn, "", Some(hash)) {
                    info!(
                        "Re-upload of {filename} matches existing song {} (id={}); keeping its source",
                        existing.name, existing.id
                    );
                    return Ok(existing);
                }
            }
        }

        let name = self.unique_song_name(base_name, &ext);
        let dest = song_path_with_ext(&name, &ext);
        if let Some(parent) = std::path::Path::new(&dest).parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // The upload lands in the songs dir, so `rename` is atomic. A temp
        // dir on another filesystem falls back to copy + remove.
        if std::fs::rename(temp, &dest).is_err() {
            std::fs::copy(temp, &dest)
                .map_err(|e| format!("failed to store upload in {dest}: {e}"))?;
            let _ = std::fs::remove_file(temp);
        }

        let conn = self.lock_conn();
        let id = Self::insert_song(&conn, &name, &dest).map_err(|e| e.to_string())?;
        let duration_secs = probe_duration_secs(&dest);
        if let Some(secs) = duration_secs {
            if let Err(e) = Self::update_duration_secs(&conn, id, secs) {
                warn!("Could not update duration_secs for {name}: {e}");
            }
        }
        let now = unix_secs();
        let source_metadata = serde_json::json!({
            "original_filename": filename,
            "uploaded_at": now,
        })
        .to_string();
        if let Err(e) = conn.execute(
            "UPDATE songs SET
                 content_hash  = ?1,
                 source_type   = 'upload',
                 source_path   = NULL,
                 source_created_at = ?2,
                 source_metadata   = ?3
             WHERE id = ?4 AND (source_type IS NULL OR source_type = '')",
            params![content_hash, now, source_metadata, id],
        ) {
            warn!("Could not record upload source for {name}: {e}");
        }
        let tagged = match crate::metadata::apply_file_tags(&conn, id, &dest) {
            Ok(n) => n,
            Err(e) => {
                warn!("Could not apply file tags for {name}: {e}");
                0
            }
        };
        let song = conn
            .query_row("SELECT * FROM songs WHERE id = ?1", params![id], song_from_row)
            .map_err(|e| format!("could not read back song {id}: {e}"))?;
        drop(conn);

        info!(
            "Imported upload {filename} as {name} (id={id}, {tagged} tag field(s)) at {dest}"
        );
        Ok(song)
    }

    /// Import every path, collecting per-file failures so one bad file does
    /// not abort a whole batch. Never panics: each error becomes an
    /// `ImportFailure` the CLI/GUI can render.
    pub fn import_files(&mut self, paths: Vec<String>) -> (Vec<Song>, Vec<ImportFailure>) {
        let mut imported = Vec::new();
        let mut failed = Vec::new();
        for path in paths {
            match self.import_file(&path) {
                Ok(song) => imported.push(song),
                Err(e) => {
                    warn!("import failed for {path}: {e}");
                    failed.push(ImportFailure { path, error: e });
                }
            }
        }
        (imported, failed)
    }

    /// Pick a song name that collides with neither an existing DB row nor a
    /// file already in the library dir. `base` is kept intact; only the
    /// suffix is added (`name`, `name (2)`, `name (3)`, …).
    fn unique_song_name(&self, base: &str, ext: &str) -> String {
        Self::unique_name(&self.lock_conn(), base, ext)
    }

    /// Shared name-collision helper for imports and direct URL downloads.
    fn unique_name(conn: &Connection, base: &str, ext: &str) -> String {
        let mut n = 1usize;
        loop {
            let candidate = if n == 1 {
                base.to_string()
            } else {
                format!("{base} ({n})")
            };
            let in_db: bool = conn
                .query_row("SELECT 1 FROM songs WHERE name = ?1", params![candidate], |_| {
                    Ok(())
                })
                .is_ok();
            let on_disk = std::path::Path::new(&song_path_with_ext(&candidate, ext)).exists();
            if !in_db && !on_disk {
                return candidate;
            }
            n += 1;
            if n > 999 {
                // Pathological fallback: never loop forever on a directory
                // the daemon cannot fully enumerate.
                return format!("{base} ({})", unix_secs());
            }
        }
    }

    /// Fetch `limit` yt-dlp search candidates for `query` without downloading.
    /// Returns parsed `YtCandidate` records. Bad JSON lines and yt-dlp
    /// non-zero exit are tolerated as much as possible: an empty list is
    /// returned when nothing parsed, while a yt-dlp startup failure surfaces
    /// a descriptive error string so the CLI can show it to the user.
    ///
    /// Lives as an associated function (no `&self`) so the HTTP handler can
    /// release the daemon state mutex before spawning yt-dlp. Earlier
    /// revisions invoked this as `state.search_yt_sync(...)` *while*
    /// holding the single-threaded `tiny_http` request handler's state
    /// guard, which froze the entire daemon (including `/init`, `/queue`,
    /// `/now-playing`) for the full duration of a yt-dlp search — typically
    /// 30+ seconds on a slow network. Mirrors the lock-free pattern already
    /// used for `init_sync` below.
    pub fn search_yt_sync(query: &str, limit: usize) -> Result<Vec<YtCandidate>, String> {
        let limit = limit.max(1);
        let src = format!("ytsearch{limit}:{query}");
        debug!("yt-dlp search: {src}");
        let output = std::process::Command::new("yt-dlp")
            .args(["--no-warnings", "-j", &src])
            .output();
        let out = match output {
            Ok(o) => o,
            Err(e) => {
                error!("yt-dlp not available: {e}");
                return Err(format!("yt-dlp unavailable: {e}"));
            }
        };
        let mut results = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(line) {
                Ok(v) => {
                    let id = v.get("id").and_then(|x| x.as_str()).unwrap_or_default().to_string();
                    let title = v
                        .get("title")
                        .and_then(|x| x.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let uploader = pick_uploader(&v);
                    let duration_secs = v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let view_count = v.get("view_count").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let url = v
                        .get("webpage_url")
                        .and_then(|x| x.as_str())
                        .or_else(|| v.get("url").and_then(|x| x.as_str()))
                        .unwrap_or_default()
                        .to_string();
                    let thumbnail = pick_thumbnail(&v);
                    if id.is_empty() || url.is_empty() {
                        continue;
                    }
                    results.push(YtCandidate {
                        id,
                        title,
                        uploader,
                        duration_secs,
                        url,
                        thumbnail,
                        view_count,
                    });
                }
                Err(e) => {
                    warn!("yt-dlp: skipping malformed JSON line: {e}");
                }
            }
        }
        // yt-dlp prints one JSON object per result. If it returned 0 objects
        // AND a non-zero exit code, surface stderr so the CLI can show it.
        if results.is_empty() && !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let msg = stderr.trim();
            if !msg.is_empty() {
                warn!("yt-dlp search produced no results and exited non-zero: {msg}");
            }
        }
        Ok(results)
    }

    /// Fetch view counts for a batch of YouTube video ids in ONE yt-dlp
    /// call (`-j "https://youtu.be/<id>"` per id, merged into a single
    /// invocation). Returns a map id → view count; ids yt-dlp couldn't
    /// resolve are simply absent. Used by the ranking post-pass to enrich
    /// the top candidates when the auto-pick is uncertain. Errors surface
    /// as `Err` so the caller can skip enrichment gracefully.
    pub fn search_yt_view_counts(ids: &[String]) -> Result<std::collections::HashMap<String, f64>, String> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let targets: Vec<String> = ids
            .iter()
            .filter(|id| !id.trim().is_empty())
            .map(|id| format!("https://youtu.be/{}", id.trim()))
            .collect();
        if targets.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let output = std::process::Command::new("yt-dlp")
            .args(["--no-warnings", "--flat-playlist", "-j"])
            .args(&targets)
            .output();
        let out = match output {
            Ok(o) => o,
            Err(e) => return Err(format!("yt-dlp unavailable: {e}")),
        };
        let mut counts = std::collections::HashMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(line) {
                Ok(v) => {
                    let Some(id) = v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string()) else {
                        continue;
                    };
                    let vc = v.get("view_count").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    counts.insert(id, vc);
                }
                Err(e) => warn!("yt-dlp view-count fetch: skipping malformed JSON line: {e}"),
            }
        }
        Ok(counts)
    }

    /// Clear the queue (memory + DB). The song that is currently playing is
    /// left alone — it is detached from the queue, so after a clear it simply
    /// finishes and the engine goes idle. This is the standard player
    /// behaviour: "clear" means "drop what's coming up", not "stop playing".
    /// The cycle snapshot is cleared too, so an active repeat-all cannot
    /// resurrect the queue right after the user emptied it.
    pub fn clear_queue(&mut self) -> Result<(), String> {
        self.deactivate_smart();
        self.queue.clear();
        self.cycle_snapshot.clear();
        Self::queue_clear_db(&self.lock_conn()).map_err(|e| e.to_string())?;
        info!("Queue cleared ({} kept playing)",
              self.current.as_ref().map(|s| s.name.as_str()).unwrap_or("nothing"));
        Ok(())
    }

    // ------------------------------------------------------------------
    // Queue lifecycle (used by the playback tick and HTTP handlers)
    // ------------------------------------------------------------------

    /// Remove the head of the queue and return it. Used only when the head
    /// is *becoming* the current song — it is not a playback event, so no
    /// history is involved (use `record_history` for that).
    fn pop_head(&mut self) -> Option<Song> {
        if self.queue.is_empty() {
            return None;
        }
        let song = self.queue.remove(0);
        if let Err(e) = self.delete_first_queue_row(song.id) {
            warn!("failed to remove queue row for song {}: {e}", song.id);
        }
        Some(song)
    }

    /// Delete the oldest queue row for `song_id` from the DB.
    fn delete_first_queue_row(&self, song_id: i64) -> rusqlite::Result<()> {
        let conn = self.lock_conn();
        conn.execute(
            "DELETE FROM queue
             WHERE song_id = ?1
               AND position = (
                   SELECT MIN(position) FROM queue WHERE song_id = ?1
               )",
            params![song_id],
        )?;
        Ok(())
    }

    /// Promote the head of the queue to `current` and start playing it.
    /// Returns the promoted song. The tick calls this only when the audio
    /// engine is idle.
    pub fn promote_next(&mut self) -> Option<Song> {
        let song = self.pop_head()?;
        info!("Starting playback: {} ({})", song.name, song.path);
        self.current = Some(song.clone());
        self.promoted_at = Some(Instant::now());
        self.last_elapsed_secs = 0.0;
        self.audio_handle
            .send(crate::audio::AudioCmd::Play(song.path.clone()));
        if self.smart.active {
            self.smart_refill();
        }
        Some(song)
    }

    /// Skip the song that is currently playing. Returns the skipped song.
    /// No history row is written (a skip means the user did not want to
    /// hear it), and repeat-mode rules do not re-queue it.
    pub fn skip(&mut self) -> Result<Option<Song>, String> {
        let Some(skipped) = self.current.take() else {
            // Nothing is playing. If the queue still has a head (e.g. the
            // audio engine never got a chance to start it), drop it anyway
            // so "skip" always makes forward progress.
            let popped = self.pop_head();
            if self.smart.active {
                self.smart_refill();
            }
            return Ok(popped);
        };
        let snap = self.audio_handle.snapshot();
        let elapsed = if snap.elapsed_secs() > 0.0 {
            snap.elapsed_secs()
        } else {
            self.last_elapsed_secs
        };
        let duration_hint = snap.duration_secs.filter(|d| *d > 0.0);
        let event = self.new_listening_event(&skipped, elapsed, duration_hint, false, true);
        self.record_listening_event(event);
        self.audio_handle.send(crate::audio::AudioCmd::Stop);
        self.promoted_at = None;
        self.last_elapsed_secs = 0.0;
        if self.smart.active {
            self.smart_refill();
        }
        info!("Skipped {}", skipped.name);
        Ok(Some(skipped))
    }

    /// Remove the entry at `pos` (1-based, as shown in `/queue` output)
    /// from the queue without touching playback. Returns the removed song.
    pub fn remove_from_queue(&mut self, pos: usize) -> Result<Song, String> {
        self.deactivate_smart();
        if pos == 0 {
            return Err("positions are 1-based".to_string());
        }
        if pos > self.queue.len() {
            return Err(format!(
                "position out of range (queue has {} song(s))",
                self.queue.len()
            ));
        }
        let song = self.queue.remove(pos - 1);
        // Re-persist the whole queue: positions shift after a removal.
        {
            let conn = self.lock_conn();
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &self.queue {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
        }
        self.cycle_snapshot = self.queue.clone();
        info!("Removed {} from queue (pos {pos})", song.name);
        Ok(song)
    }

    /// Jump playback to the entry at `pos` (1-based): start it immediately
    /// and drop every entry before it (they were passed over). Entries after
    /// it keep their order. Returns the song now playing.
    pub fn jump_to(&mut self, pos: usize) -> Result<Song, String> {
        self.deactivate_smart();
        if pos == 0 {
            return Err("positions are 1-based".to_string());
        }
        if pos > self.queue.len() {
            return Err(format!(
                "position out of range (queue has {} song(s))",
                self.queue.len()
            ));
        }
        let song = self.queue.remove(pos - 1);
        if let Err(e) = self.delete_first_queue_row(song.id) {
            warn!("failed to remove queue row for song {}: {e}", song.id);
        }
        // The song playing up to this moment was cut short by the jump:
        // record it as a skipped listening event with the real position.
        if let Some(prev) = self.current.take() {
            let snap = self.audio_handle.snapshot();
            let elapsed = if snap.elapsed_secs() > 0.0 {
                snap.elapsed_secs()
            } else {
                self.last_elapsed_secs
            };
            let duration_hint = snap.duration_secs.filter(|d| *d > 0.0);
            let event = self.new_listening_event(&prev, elapsed, duration_hint, false, true);
            self.record_listening_event(event);
        }
        // Drop the passed-over songs from memory and DB.
        let discarded: Vec<Song> = self.queue.drain(..pos - 1).collect();
        if !discarded.is_empty() {
            let conn = self.lock_conn();
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &self.queue {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
        }
        self.cycle_snapshot = self.queue.clone();
        info!(
            "Jumping to {} (pos {pos}; {} skipped over)",
            song.name,
            discarded.len()
        );
        self.current = Some(song.clone());
        self.promoted_at = Some(Instant::now());
        self.last_elapsed_secs = 0.0;
        self.audio_handle
            .send(crate::audio::AudioCmd::Play(song.path.clone()));
        Ok(song)
    }

    /// Move the entry at `pos` (1-based) to a new position in the queue.
    pub fn reorder_queue(&mut self, from: usize, to: usize) -> Result<(), String> {
        self.deactivate_smart();
        if from == 0 || to == 0 {
            return Err("positions are 1-based".to_string());
        }
        if from > self.queue.len() || to > self.queue.len() {
            return Err(format!(
                "position out of range (queue has {} song(s))",
                self.queue.len()
            ));
        }
        if from == to {
            return Ok(());
        }
        let song = self.queue.remove(from - 1);
        self.queue.insert(to - 1, song);
        {
            let conn = self.lock_conn();
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &self.queue {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
        }
        self.cycle_snapshot = self.queue.clone();
        info!("Queue reordered: {from} -> {to}");
        Ok(())
    }

    // ------------------------------------------------------------------
    // History / stats
    // ------------------------------------------------------------------

    pub fn list_history(&self, limit: usize) -> Vec<HistoryEntry> {
        let conn = self.lock_conn();
        let limit = limit.max(1) as i64;
        let mut stmt = match conn.prepare(
            "SELECT h.id, h.song_id, s.name, h.played_at, h.duration_secs_played
             FROM history h LEFT JOIN songs s ON s.id = h.song_id
             ORDER BY h.played_at DESC
             LIMIT ?1",
        ) {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to list history: {e}");
                return Vec::new();
            }
        };
        stmt.query_map(params![limit], |row| {
            Ok(HistoryEntry {
                id: row.get(0)?,
                song_id: row.get(1)?,
                song_name: row.get(2)?,
                played_at: row.get(3)?,
                duration_secs_played: row.get(4)?,
            })
        })
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// Snapshot of the current jobs (most-recently-started first).
    pub fn list_downloads(&self) -> Vec<DownloadJob> {
        let mut jobs: Vec<DownloadJob> = self
            .download_jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        jobs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        jobs
    }

    pub fn stats(&self) -> Stats {
        let conn = self.lock_conn();
        let total_plays: i64 = conn
            .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
            .unwrap_or(0);
        let total_secs: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(duration_secs_played), 0) FROM history",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);

        let mut stmt = match conn.prepare(
            "SELECT h.song_id, s.name, COUNT(*) AS plays,
                    COALESCE(SUM(h.duration_secs_played), 0) AS total_secs
             FROM history h LEFT JOIN songs s ON s.id = h.song_id
             GROUP BY h.song_id
             ORDER BY plays DESC, total_secs DESC
             LIMIT 10",
        ) {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to compute stats: {e}");
                return Stats {
                    total_plays,
                    total_secs,
                    top_songs: Vec::new(),
                };
            }
        };
        let top_songs: Vec<TopSong> = stmt
            .query_map([], |row| {
                Ok(TopSong {
                    song_id: row.get(0)?,
                    name: row.get(1)?,
                    plays: row.get(2)?,
                    total_secs: row.get(3)?,
                })
            })
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default();

        Stats {
            total_plays,
            total_secs,
            top_songs,
        }
    }

    // ------------------------------------------------------------------
    // Playlists
    // ------------------------------------------------------------------

    pub fn list_playlists(&self) -> Vec<Playlist> {
        let conn = self.lock_conn();
        let mut stmt = match conn.prepare("SELECT id, name FROM playlists ORDER BY name") {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to list playlists: {e}");
                return Vec::new();
            }
        };

        let ids: Vec<(i64, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default();
        drop(stmt);

        ids.into_iter()
            .map(|(id, name)| {
                let songs = Self::load_playlist_songs(&conn, id);
                Playlist { id, name, songs }
            })
            .collect()
    }

    fn load_playlist_songs(conn: &Connection, playlist_id: i64) -> Vec<Song> {
        let mut stmt = match conn.prepare(
            "SELECT s.*
             FROM playlist_songs ps JOIN songs s ON s.id = ps.song_id
             WHERE ps.playlist_id = ?1
             ORDER BY ps.position ASC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(params![playlist_id], song_from_row)
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn create_playlist(&self, name: &str) -> Result<Playlist, String> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT OR IGNORE INTO playlists (name) VALUES (?1)",
            params![name],
        )
        .map_err(|e| e.to_string())?;
        let id: i64 = conn
            .query_row(
                "SELECT id FROM playlists WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        info!("Created playlist {name} (id={id})");
        Ok(Playlist {
            id,
            name: name.to_string(),
            songs: Vec::new(),
        })
    }

    pub fn delete_playlist(&self, name: &str) -> Result<(), String> {
        let conn = self.lock_conn();
        let affected = conn
            .execute("DELETE FROM playlists WHERE name = ?1", params![name])
            .map_err(|e| e.to_string())?;
        if affected == 0 {
            return Err(format!("playlist not found: {name}"));
        }
        info!("Deleted playlist {name}");
        Ok(())
    }

    pub fn remove_from_playlist(&self, playlist: &str, song_id: i64) -> Result<Playlist, String> {
        let conn = self.lock_conn();
        let playlist_id: i64 = conn
            .query_row(
                "SELECT id FROM playlists WHERE name = ?1",
                params![playlist],
                |row| row.get(0),
            )
            .map_err(|_| format!("playlist not found: {playlist}"))?;

        let affected = conn
            .execute(
                "DELETE FROM playlist_songs WHERE playlist_id = ?1 AND song_id = ?2",
                params![playlist_id, song_id],
            )
            .map_err(|e| e.to_string())?;
        if affected == 0 {
            return Err(format!("song {song_id} not in playlist {playlist}"));
        }
        Self::compact_playlist_positions(&conn, playlist_id).map_err(|e| e.to_string())?;
        info!("Removed song {song_id} from playlist {playlist}");
        Ok(Playlist {
            id: playlist_id,
            name: playlist.to_string(),
            songs: Self::load_playlist_songs(&conn, playlist_id),
        })
    }

    pub fn reorder_playlist(
        &self,
        playlist: &str,
        from: usize,
        to: usize,
    ) -> Result<Playlist, String> {
        if from == 0 || to == 0 {
            return Err("positions are 1-based".to_string());
        }
        let conn = self.lock_conn();
        let playlist_id: i64 = conn
            .query_row(
                "SELECT id FROM playlists WHERE name = ?1",
                params![playlist],
                |row| row.get(0),
            )
            .map_err(|_| format!("playlist not found: {playlist}"))?;

        let songs = Self::load_playlist_songs(&conn, playlist_id);
        if from > songs.len() || to > songs.len() {
            return Err(format!(
                "position out of range (playlist has {} songs)",
                songs.len()
            ));
        }
        let mut order = songs.clone();
        let moved = order.remove(from - 1);
        order.insert(to - 1, moved);

        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        for (idx, s) in order.iter().enumerate() {
            tx.execute(
                "UPDATE playlist_songs SET position = ?1
                 WHERE playlist_id = ?2 AND song_id = ?3",
                params![idx as i64 + 1, playlist_id, s.id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        info!("Reordered playlist {playlist}: {from} -> {to}");
        Ok(Playlist {
            id: playlist_id,
            name: playlist.to_string(),
            songs: Self::load_playlist_songs(&conn, playlist_id),
        })
    }

    fn compact_playlist_positions(conn: &Connection, playlist_id: i64) -> rusqlite::Result<()> {
        let songs = Self::load_playlist_songs(conn, playlist_id);
        for (idx, s) in songs.iter().enumerate() {
            conn.execute(
                "UPDATE playlist_songs SET position = ?1
                 WHERE playlist_id = ?2 AND song_id = ?3",
                params![idx as i64 + 1, playlist_id, s.id],
            )?;
        }
        Ok(())
    }

    pub fn rename_playlist(&self, old: &str, new: &str) -> Result<Playlist, String> {
        let conn = self.lock_conn();
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let affected = tx
            .execute(
                "UPDATE playlists SET name = ?1 WHERE name = ?2",
                params![new, old],
            )
            .map_err(|e| e.to_string())?;
        if affected == 0 {
            tx.rollback().ok();
            return Err(format!("playlist not found: {old}"));
        }
        let playlist_id: i64 = match tx.query_row(
            "SELECT id FROM playlists WHERE name = ?1",
            params![new],
            |row| row.get(0),
        ) {
            Ok(id) => id,
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                tx.rollback().ok();
                return Err(format!("playlist name already exists: {new}"));
            }
            Err(e) => {
                tx.rollback().ok();
                return Err(e.to_string());
            }
        };
        tx.commit().map_err(|e| e.to_string())?;
        info!("Renamed playlist {old} -> {new}");
        Ok(Playlist {
            id: playlist_id,
            name: new.to_string(),
            songs: Self::load_playlist_songs(&conn, playlist_id),
        })
    }

    pub fn duplicate_playlist(&self, src: &str, dest: &str) -> Result<Playlist, String> {
        let conn = self.lock_conn();
        let playlist_id: i64 = match conn.query_row(
            "SELECT id FROM playlists WHERE name = ?1",
            params![src],
            |row| row.get(0),
        ) {
            Ok(id) => id,
            Err(_) => return Err(format!("playlist not found: {src}")),
        };
        let songs = Self::load_playlist_songs(&conn, playlist_id);
        let new_id = match self.create_playlist(dest) {
            Ok(pl) => pl.id,
            Err(e) => return Err(e),
        };
        for s in &songs {
            Self::playlist_append_db(&conn, new_id, s.id).map_err(|e| e.to_string())?;
        }
        info!("Duplicated playlist {src} -> {dest} ({} songs)", songs.len());
        Ok(Playlist {
            id: new_id,
            name: dest.to_string(),
            songs,
        })
    }

    pub fn add_to_playlist(
        &self,
        playlist: &str,
        query: &str,
    ) -> Result<(Playlist, Song), String> {
        let song = self
            .search(query)
            .ok_or_else(|| format!("song not found: {query}"))?;
        let conn = self.lock_conn();
        let playlist_id: i64 = conn
            .query_row(
                "SELECT id FROM playlists WHERE name = ?1",
                params![playlist],
                |row| row.get(0),
            )
            .map_err(|_| format!("playlist not found: {playlist}"))?;
        Self::playlist_append_db(&conn, playlist_id, song.id).map_err(|e| e.to_string())?;
        info!("Added {} to playlist {}", song.name, playlist);
        let pl = Playlist {
            id: playlist_id,
            name: playlist.to_string(),
            songs: Self::load_playlist_songs(&conn, playlist_id),
        };
        Ok((pl, song))
    }

    pub fn play_playlist(&mut self, name: &str) -> Result<Playlist, String> {
        self.deactivate_smart();
        let (playlist_id, songs) = {
            let conn = self.lock_conn();
            let playlist_id: i64 = conn
                .query_row(
                    "SELECT id FROM playlists WHERE name = ?1",
                    params![name],
                    |row| row.get(0),
                )
                .map_err(|_| format!("playlist not found: {name}"))?;
            let songs = Self::load_playlist_songs(&conn, playlist_id);
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &songs {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
            (playlist_id, songs)
        };
        // DB guard dropped; safe to mutate self.queue / cycle_snapshot
        // without re-borrowing self.
        self.queue = songs.clone();
        self.cycle_snapshot = songs.clone();
        info!("Playing playlist {name} ({} songs)", songs.len());
        Ok(Playlist {
            id: playlist_id,
            name: name.to_string(),
            songs,
        })
    }

    pub fn get_playlist(&self, name: &str) -> Result<Playlist, String> {
        let conn = self.lock_conn();
        let playlist_id: i64 = conn
            .query_row(
                "SELECT id FROM playlists WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .map_err(|_| format!("playlist not found: {name}"))?;
        Ok(Playlist {
            id: playlist_id,
            name: name.to_string(),
            songs: Self::load_playlist_songs(&conn, playlist_id),
        })
    }

    // ------------------------------------------------------------------
    // Smart (rule-based) playlists
    // ------------------------------------------------------------------

    /// Evaluate a rule set against the library. Returns matching songs in
    /// the requested order, truncated to `limit` when set.
    fn evaluate_smart_rules(
        conn: &Connection,
        rules: &SmartPlaylistRules,
    ) -> Vec<Song> {
        use std::collections::HashMap;
        let now = unix_secs();
        let mut stats: HashMap<i64, (i64, Option<i64>)> = HashMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT song_id, COUNT(*), MAX(played_at) FROM history GROUP BY song_id",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            }) {
                for (id, plays, last) in rows.flatten() {
                    stats.insert(id, (plays, last));
                }
            }
        }

        let contains = |hay: &Option<String>, needle: &Option<String>| -> bool {
            match needle.as_deref().map(|s| s.trim().to_lowercase()) {
                Some(n) if !n.is_empty() => hay
                    .as_deref()
                    .map(|h| h.to_lowercase().contains(&n))
                    .unwrap_or(false),
                _ => true,
            }
        };

        let mut songs: Vec<Song> = Self::list_songs(conn, None, None, None)
            .into_iter()
            .filter(|s| {
                if !contains(&s.genre, &rules.genre) {
                    return false;
                }
                if let Some(a) = rules.artist.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
                    let needle = a.to_lowercase();
                    let hit = s
                        .artist
                        .as_deref()
                        .or(s.album_artist.as_deref())
                        .map(|v| v.to_lowercase().contains(&needle))
                        .unwrap_or(false);
                    if !hit {
                        return false;
                    }
                }
                if !contains(&s.album, &rules.album) {
                    return false;
                }
                if let Some(min) = rules.min_rating {
                    if s.rating.unwrap_or(0) < min {
                        return false;
                    }
                }
                if let Some(min) = rules.min_year {
                    if s.release_year.map(|y| y < min).unwrap_or(true) {
                        return false;
                    }
                }
                if let Some(max) = rules.max_year {
                    if s.release_year.map(|y| y > max).unwrap_or(true) {
                        return false;
                    }
                }
                let (plays, last_played) = stats.get(&s.id).copied().unwrap_or((0, None));
                if let Some(days) = rules.played_within_days.filter(|d| *d > 0) {
                    let cutoff = now - days * 86_400;
                    if last_played.map(|t| t < cutoff).unwrap_or(true) {
                        return false;
                    }
                }
                if let Some(days) = rules.not_played_days.filter(|d| *d > 0) {
                    let cutoff = now - days * 86_400;
                    if last_played.map(|t| t >= cutoff).unwrap_or(false) {
                        return false;
                    }
                }
                if let Some(min) = rules.min_plays {
                    if plays < min {
                        return false;
                    }
                }
                if let Some(max) = rules.max_plays {
                    if plays > max {
                        return false;
                    }
                }
                true
            })
            .collect();

        let plays_of = |id: i64| stats.get(&id).map(|(p, _)| *p).unwrap_or(0);
        let last_of = |id: i64| stats.get(&id).and_then(|(_, l)| *l);
        match rules.sort.as_deref().unwrap_or("name").trim().to_lowercase().as_str() {
            "rating" => songs.sort_by(|a, b| {
                let ra = a.rating.unwrap_or(0);
                let rb = b.rating.unwrap_or(0);
                rb.cmp(&ra).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            "plays" => songs.sort_by(|a, b| {
                plays_of(b.id)
                    .cmp(&plays_of(a.id))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            "last_played" => songs.sort_by(|a, b| {
                last_of(b.id)
                    .unwrap_or(0)
                    .cmp(&last_of(a.id).unwrap_or(0))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            "year" => songs.sort_by(|a, b| {
                b.release_year
                    .unwrap_or(0)
                    .cmp(&a.release_year.unwrap_or(0))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            "random" => {
                use rand::seq::SliceRandom;
                songs.shuffle(&mut rand::thread_rng());
            }
            _ => songs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        }
        if let Some(limit) = rules.limit.filter(|l| *l > 0) {
            songs.truncate(limit);
        }
        songs
    }

    pub fn list_smart_playlists(&self) -> Vec<SmartPlaylist> {
        let conn = self.lock_conn();
        let mut stmt = match conn.prepare(
            "SELECT id, name, rules FROM smart_playlists ORDER BY name COLLATE NOCASE",
        ) {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to list smart playlists: {e}");
                return Vec::new();
            }
        };
        let rows: Vec<(i64, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default();
        drop(stmt);
        rows.into_iter()
            .map(|(id, name, rules_json)| {
                let rules: SmartPlaylistRules =
                    serde_json::from_str(&rules_json).unwrap_or_default();
                let songs = Self::evaluate_smart_rules(&conn, &rules);
                SmartPlaylist {
                    id,
                    name,
                    rules,
                    song_count: songs.len(),
                    songs,
                }
            })
            .collect()
    }

    pub fn get_smart_playlist(&self, name: &str) -> Result<SmartPlaylist, String> {
        let conn = self.lock_conn();
        let (id, rules_json): (i64, String) = conn
            .query_row(
                "SELECT id, rules FROM smart_playlists WHERE name = ?1",
                params![name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| format!("smart playlist not found: {name}"))?;
        let rules: SmartPlaylistRules =
            serde_json::from_str(&rules_json).unwrap_or_default();
        let songs = Self::evaluate_smart_rules(&conn, &rules);
        Ok(SmartPlaylist {
            id,
            name: name.to_string(),
            rules,
            song_count: songs.len(),
            songs,
        })
    }

    /// Create a smart playlist, or replace the rules of an existing one.
    pub fn save_smart_playlist(
        &self,
        name: &str,
        rules: &SmartPlaylistRules,
    ) -> Result<SmartPlaylist, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("playlist name must not be empty".to_string());
        }
        let rules_json = serde_json::to_string(rules).map_err(|e| e.to_string())?;
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO smart_playlists (name, rules, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET rules = excluded.rules",
            params![name, rules_json, unix_secs()],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        info!("Saved smart playlist {name}");
        self.get_smart_playlist(name)
    }

    pub fn delete_smart_playlist(&self, name: &str) -> Result<(), String> {
        let conn = self.lock_conn();
        let affected = conn
            .execute(
                "DELETE FROM smart_playlists WHERE name = ?1",
                params![name],
            )
            .map_err(|e| e.to_string())?;
        if affected == 0 {
            return Err(format!("smart playlist not found: {name}"));
        }
        info!("Deleted smart playlist {name}");
        Ok(())
    }

    /// Rename a smart playlist and/or replace its rules.
    pub fn update_smart_playlist(
        &self,
        old_name: &str,
        new_name: Option<&str>,
        rules: Option<&SmartPlaylistRules>,
    ) -> Result<SmartPlaylist, String> {
        let target_name = new_name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(old_name)
            .to_string();
        let rules_json = match rules {
            Some(r) => Some(serde_json::to_string(r).map_err(|e| e.to_string())?),
            None => None,
        };
        let conn = self.lock_conn();
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let affected = tx
            .execute(
                "UPDATE smart_playlists
                 SET name = ?1, rules = COALESCE(?2, rules)
                 WHERE name = ?3",
                params![target_name, rules_json, old_name],
            )
            .map_err(|e| e.to_string())?;
        if affected == 0 {
            tx.rollback().ok();
            return Err(format!("smart playlist not found: {old_name}"));
        }
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn);
        info!("Updated smart playlist {old_name} -> {target_name}");
        self.get_smart_playlist(&target_name)
    }

    /// Evaluate a smart playlist and make it the playback queue.
    pub fn play_smart_playlist(&mut self, name: &str) -> Result<SmartPlaylist, String> {
        let pl = self.get_smart_playlist(name)?;
        if pl.songs.is_empty() {
            return Err(format!("smart playlist {name} matches no songs"));
        }
        self.deactivate_smart();
        {
            let conn = self.lock_conn();
            Self::queue_clear_db(&conn).map_err(|e| e.to_string())?;
            for s in &pl.songs {
                Self::queue_append_db(&conn, s.id).map_err(|e| e.to_string())?;
            }
        }
        self.queue = pl.songs.clone();
        self.cycle_snapshot = pl.songs.clone();
        info!("Playing smart playlist {name} ({} songs)", pl.songs.len());
        Ok(pl)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SongScore {
    pub id: i64,
    pub name: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub rating: Option<i64>,
    pub score: f64,
    pub plays: u64,
    pub completed_plays: u64,
    pub skips: u64,
    pub last_played_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SmartStatus {
    pub active: bool,
    pub mode: String,
    pub session_id: Option<String>,
    pub current: Option<Song>,
    pub queue: Vec<Song>,
    pub queue_size: usize,
    pub recent_played: Vec<i64>,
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

// --------------------------------------------------------------------
// Free helpers / async download dispatch (outside `impl DaemonState`
// because `&Arc<Mutex<Self>>` is not a valid method-receiver type).
// --------------------------------------------------------------------

fn unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// SHA-256 of a file, used only for re-import duplicate detection.
/// Unreadable files return `None` (the import itself will then fail with a
/// useful error rather than a hash error).
fn sha256_file(path: &std::path::Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(format!("{:x}", hasher.finalize()))
}

/// Look up an existing library row by content hash first (the same bytes
/// imported from a different path) and original source path second.
fn find_import_duplicate(
    conn: &Connection,
    canonical_src: &str,
    content_hash: Option<&str>,
) -> Option<Song> {
    if let Some(hash) = content_hash {
        if let Ok(song) = conn
            .query_row(
                "SELECT * FROM songs WHERE content_hash = ?1 LIMIT 1",
                params![hash],
                song_from_row,
            )
            .optional()
        {
            return song;
        }
    }
    conn.query_row(
        "SELECT * FROM songs WHERE source_path = ?1 LIMIT 1",
        params![canonical_src],
        song_from_row,
    )
    .optional()
    .ok()
    .flatten()
}

/// Extract a YouTube video id from the common URL shapes.
pub(crate) fn youtube_video_id(url: &str) -> Option<String> {
    if let Some(rest) = url.split("v=").nth(1) {
        let id = rest.split(['&', '#']).next().unwrap_or("");
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    for marker in ["youtu.be/", "/shorts/", "/embed/", "/v/"] {
        if let Some(rest) = url.split(marker).nth(1) {
            let id = rest.split(['?', '&', '#', '/']).next().unwrap_or("");
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// Resolve `(webpage_url, video_id, title)` for a download source. Explicit
/// URLs need no network; legacy `ytsearchN:` sources are resolved via one
/// lightweight yt-dlp metadata call. Failure keeps the source as `None`
/// rather than inventing a URL.
fn youtube_source_info(source: &str) -> (Option<String>, Option<String>, Option<String>) {
    if source.starts_with("http://") || source.starts_with("https://") {
        return (
            Some(source.to_string()),
            youtube_video_id(source),
            None,
        );
    }
    let output = std::process::Command::new("yt-dlp")
        .args([
            "--no-warnings",
            "--skip-download",
            "--print",
            "%(webpage_url)s",
            "--print",
            "%(id)s",
            "--print",
            "%(title)s",
            source,
        ])
        .output();
    let Ok(out) = output else {
        return (None, None, None);
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines();
    let url = lines.next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let id = lines.next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let title = lines.next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    (url, id, title)
}

/// Pick the best "artist / uploader" string for a yt-dlp JSON line.
/// Prefer explicit `artist`, then `channel`, then `uploader`, then `creator`
/// — falls back to an empty string so the CLI formatter doesn't have to
/// special-case missing data.
fn pick_uploader(v: &serde_json::Value) -> String {
    for key in ["artist", "channel", "uploader", "creator"] {
        if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

/// Pick a thumbnail URL for a yt-dlp JSON line. Prefers the largest entry in
/// the `thumbnails[]` array (when yt-dlp emits per-resolution variants);
/// falls back to the singular `thumbnail` field. `None` is returned when
/// yt-dlp shipped no cover art at all (rare, but possible for short-lived
/// uploads or age-restricted items).
fn pick_thumbnail(v: &serde_json::Value) -> Option<String> {
    if let Some(arr) = v.get("thumbnails").and_then(|x| x.as_array()) {
        let mut best: Option<(i64, &str)> = None;
        for entry in arr {
            let url = entry.get("url").and_then(|x| x.as_str());
            let h = entry.get("height").and_then(|x| x.as_i64()).unwrap_or(0);
            if let Some(u) = url {
                match best {
                    Some((bh, _)) if bh >= h => {}
                    _ => best = Some((h, u)),
                }
            }
        }
        if let Some((_, url)) = best {
            return Some(url.to_string());
        }
    }
    v.get("thumbnail")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

/// Spawn a worker thread that downloads a song and updates the matching
/// `DownloadJob`. Returns the assigned job id synchronously.
///
/// `name` is the display/storage name under which the song ends up in the
/// library. `source` is the literal argument to pass to `yt-dlp` — either an
/// explicit URL the user picked from `/search/yt` or `ytsearch1:NAME` for the
/// legacy auto-pick path.
pub fn init_async(state: &Arc<Mutex<DaemonState>>, name: String, source: String) -> i64 {
    let job_id = state
        .lock()
        .unwrap()
        .next_job_id
        .fetch_add(1, Ordering::SeqCst);
    let now = unix_secs();
    let job = DownloadJob {
        id: job_id,
        name: name.clone(),
        status: "queued".to_string(),
        song_id: None,
        error: None,
        started_at: now,
        finished_at: None,
        source: Some(source.clone()),
    };
    // Scope the locks so both MutexGuards drop together at the end of the
    // block. A temporary `state.lock()` at statement boundary would be
    // dropped before the inner `download_jobs.lock()` finishes using it.
    {
        let guard = state.lock().unwrap();
        let mut jobs = guard.download_jobs.lock().unwrap();
        jobs.insert(job_id, job);
    }
    // Clone the name so the closure can take ownership while we still print
    // the original in the debug log below.
    let name_for_worker = name.clone();
    let arc = Arc::clone(state);
    std::thread::Builder::new()
        .name(format!("sjnmusic-dl-{job_id}"))
        .spawn(move || {
            run_download_job(arc, job_id, name_for_worker, source);
        })
        .expect("failed to spawn download worker");
    debug!("Spawned download job {job_id} for {name}");
    job_id
}

/// Re-queue a failed download job with the same name and source. Returns
/// the new job id. Only jobs in the `failed` state can be retried so an
/// in-flight or finished job is never duplicated by accident.
pub fn retry_download(
    state: &Arc<Mutex<DaemonState>>,
    job_id: i64,
) -> Result<i64, String> {
    let (name, source) = {
        let guard = state
            .lock()
            .map_err(|_| "internal state error".to_string())?;
        let jobs = guard
            .download_jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let job = jobs
            .get(&job_id)
            .ok_or_else(|| format!("download job not found: {job_id}"))?;
        if job.status != "failed" {
            return Err(format!(
                "download job {job_id} is not failed (status: {})",
                job.status
            ));
        }
        let source = job
            .source
            .clone()
            .unwrap_or_else(|| format!("ytsearch1:{}", job.name));
        (job.name.clone(), source)
    };
    Ok(init_async(state, name, source))
}

/// Spawn one worker per name. Returns the assigned ids in the same order.
pub fn init_batch(state: &Arc<Mutex<DaemonState>>, names: Vec<String>) -> Vec<i64> {
    names
        .iter()
        .map(|n| {
            let source = format!("ytsearch1:{n}");
            init_async(state, n.clone(), source)
        })
        .collect()
}

fn run_download_job(
    state: Arc<Mutex<DaemonState>>,
    job_id: i64,
    name: String,
    source: String,
) {
    {
        let guard = state.lock().unwrap();
        let mut jobs = guard.download_jobs.lock().unwrap();
        if let Some(j) = jobs.get_mut(&job_id) {
            j.status = "running".to_string();
        }
    }
    // `init_sync` is now an associated function that manages its own
    // locking: it runs `yt-dlp` lock-free and only grabs the state mutex
    // for a brief DB insert at the end. Do NOT call it as
    // `state.lock().unwrap().init_sync(...)` — that would re-introduce
    // the freeze-while-downloading bug for both the CLI and the GUI.
    // Resolve legacy `ytsearch1:` sources through the scoring pipeline so
    // plain /init + init_batch downloads pick the RIGHT upload instead of
    // yt-dlp's raw search order. Explicit URLs and non-1 ytsearch counts
    // pass through verbatim (see `resolve_search_source`). Resolution runs
    // OUTSIDE the state mutex — it can spawn several yt-dlp subprocesses.
    let resolved_source = crate::youtube::resolve_search_source(&source)
        .unwrap_or_else(|| source.clone());
    if resolved_source != source {
        info!("Auto-pick resolved {source:?} → {resolved_source:?}");
    }
    let result = DaemonState::init_sync(&state, &name, &resolved_source);
    {
        let guard = state.lock().unwrap();
        let mut jobs = guard.download_jobs.lock().unwrap();
        if let Some(j) = jobs.get_mut(&job_id) {
            j.finished_at = Some(unix_secs());
            match &result {
                Ok(song) => {
                    j.status = "done".to_string();
                    j.song_id = Some(song.id);
                }
                Err(e) => {
                    j.status = "failed".to_string();
                    j.error = Some(e.clone());
                }
            }
        }
    }
    // Automatic recognition after a successful download. Runs on its own
    // thread and is a no-op when no AcoustID key is configured.
    if let Ok(song) = &result {
        crate::metadata::maybe_recognize_async(song.id);
    }
}

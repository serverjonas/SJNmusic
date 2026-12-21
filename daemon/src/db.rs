use log::{debug, info};
use rusqlite::{Connection, Transaction};

use crate::paths::{db_path, ensure_dirs};

/// Current database schema version, stored in SQLite's `user_version`.
///
/// 1: base tables (songs, queue, playlists, playlist_songs, history,
///    metadata_cache).
/// 2: song metadata/source/content columns and their indexes.
/// 3: history listening-event columns (session, completion, skip) and index.
/// 4: per-song rating (0/absent = unrated, 1..5 = stars).
/// 5: rule-based smart playlists (`smart_playlists` table).
pub const SCHEMA_VERSION: i64 = 5;

/// Every metadata/source column added after the original `songs` table.
/// Kept in one list so migration is a single idempotent loop and tests
/// can assert the complete post-condition.
const SONG_COLUMNS: &[(&str, &str)] = &[
    // ---- MusicBrainz identifiers ------------------------------------
    ("musicbrainz_recording_id", "TEXT"),
    ("musicbrainz_release_id", "TEXT"),
    ("musicbrainz_release_group_id", "TEXT"),
    ("musicbrainz_artist_id", "TEXT"),
    ("musicbrainz_release_artist_id", "TEXT"),
    ("musicbrainz_work_id", "TEXT"),
    ("musicbrainz_track_id", "TEXT"),
    // ---- AcoustID ---------------------------------------------------
    ("acoustid_id", "TEXT"),
    ("acoustid_score", "REAL"),
    ("acoustid_fingerprint", "TEXT"),
    ("acoustid_last_checked_at", "INTEGER"),
    // ---- General metadata -------------------------------------------
    ("title", "TEXT"),
    ("artist", "TEXT"),
    ("album", "TEXT"),
    ("album_artist", "TEXT"),
    ("composer", "TEXT"),
    ("songwriter", "TEXT"),
    ("arranger", "TEXT"),
    ("performer", "TEXT"),
    ("release_date", "TEXT"),
    ("original_release_date", "TEXT"),
    ("release_year", "INTEGER"),
    ("track_number", "INTEGER"),
    ("track_total", "INTEGER"),
    ("disc_number", "INTEGER"),
    ("disc_total", "INTEGER"),
    ("genre", "TEXT"),
    ("tags", "TEXT"),
    ("style", "TEXT"),
    ("recording_location", "TEXT"),
    ("language", "TEXT"),
    ("isrc", "TEXT"),
    ("label", "TEXT"),
    ("catalog_number", "TEXT"),
    ("barcode", "TEXT"),
    ("release_type", "TEXT"),
    ("release_country", "TEXT"),
    ("bpm", "REAL"),
    ("musical_key", "TEXT"),
    // ---- Technical bookkeeping --------------------------------------
    ("metadata_source", "TEXT"),
    ("metadata_confidence", "REAL"),
    ("metadata_last_updated_at", "INTEGER"),
    ("metadata_last_checked_at", "INTEGER"),
    ("metadata_status", "TEXT"),
    ("metadata_error", "TEXT"),
    // ---- Original source (never touched by metadata updates) --------
    ("source_type", "TEXT"),
    ("source_url", "TEXT"),
    ("source_path", "TEXT"),
    ("source_identifier", "TEXT"),
    ("source_title", "TEXT"),
    ("source_platform", "TEXT"),
    ("source_created_at", "INTEGER"),
    ("source_metadata", "TEXT"),
    // ---- Re-import duplicate detection ------------------------------
    ("content_hash", "TEXT"),
];

/// Listening-event columns added to the existing `history` table so Smart
/// reuses the same analytics store instead of creating a second database.
const HISTORY_COLUMNS: &[(&str, &str)] = &[
    ("session_id", "TEXT"),
    ("track_duration_secs", "REAL"),
    ("percentage_listened", "REAL"),
    ("completed", "INTEGER DEFAULT 0"),
    ("skipped", "INTEGER DEFAULT 0"),
    ("skip_position_secs", "REAL"),
];

/// Open (and configure) the SQLite database, creating tables on first run
/// and migrating older databases to the current schema.
pub fn open_db() -> Result<Connection, String> {
    ensure_dirs();
    let path = db_path();
    let conn =
        Connection::open(&path).map_err(|e| format!("Failed to open database {path}: {e}"))?;
    configure(&conn).map_err(|e| format!("Failed to configure database {path}: {e}"))?;
    init_schema(&conn)?;
    migrate(&conn)?;
    debug!("Database initialized at {path}");
    info!("Database ready");
    Ok(conn)
}

fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
}

/// Base (version 1) schema for new installs. Additive migrations below bring
/// older databases to the same shape without touching existing rows.
pub fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS songs (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            name          TEXT UNIQUE NOT NULL,
            path          TEXT NOT NULL,
            duration_secs INTEGER
         );

        CREATE TABLE IF NOT EXISTS queue (
            position INTEGER PRIMARY KEY AUTOINCREMENT,
            song_id  INTEGER NOT NULL,
            FOREIGN KEY(song_id) REFERENCES songs(id) ON DELETE CASCADE
         );

        CREATE TABLE IF NOT EXISTS playlists (
            id   INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT UNIQUE NOT NULL
         );

        CREATE TABLE IF NOT EXISTS playlist_songs (
            playlist_id INTEGER NOT NULL,
            position    INTEGER NOT NULL,
            song_id     INTEGER NOT NULL,
            PRIMARY KEY (playlist_id, position),
            FOREIGN KEY(playlist_id) REFERENCES playlists(id) ON DELETE CASCADE,
            FOREIGN KEY(song_id)     REFERENCES songs(id)     ON DELETE CASCADE
         );

         CREATE INDEX IF NOT EXISTS idx_playlist_songs_pl
             ON playlist_songs(playlist_id, position);

        CREATE TABLE IF NOT EXISTS history (
            id                   INTEGER PRIMARY KEY AUTOINCREMENT,
            song_id              INTEGER NOT NULL,
            played_at            INTEGER NOT NULL,
            duration_secs_played INTEGER NOT NULL,
            FOREIGN KEY(song_id) REFERENCES songs(id) ON DELETE CASCADE
         );

        CREATE INDEX IF NOT EXISTS idx_history_played_at
            ON history(played_at DESC);
        CREATE INDEX IF NOT EXISTS idx_history_song_id
            ON history(song_id);

        CREATE TABLE IF NOT EXISTS metadata_cache (
            cache_key  TEXT PRIMARY KEY,
            payload    TEXT NOT NULL,
            fetched_at INTEGER NOT NULL
         );

        CREATE TABLE IF NOT EXISTS smart_playlists (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT UNIQUE NOT NULL,
            rules      TEXT NOT NULL,
            created_at INTEGER NOT NULL
         );",
    )
    .map_err(|e| format!("Failed to create DB schema: {e}"))
}

/// Versioned, additive migrations. Never drops or rewrites anything, so
/// existing songs, playlists, history and other data survive every upgrade.
/// All pending steps run in one transaction, and `user_version` is updated
/// in the same transaction, so a failure leaves the old version intact.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    let stored: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|e| format!("Failed to read database schema version: {e}"))?;

    let current = if stored == 0 {
        let inferred = infer_legacy_version(conn)?;
        info!("Legacy database has no schema version; detected version {inferred}");
        inferred
    } else {
        stored
    };

    if current > SCHEMA_VERSION {
        return Err(format!(
            "Database schema version {current} is newer than this daemon supports (maximum version {SCHEMA_VERSION}); upgrade sjnmusicd"
        ));
    }

    info!("Database schema version: {current}");
    if current == SCHEMA_VERSION {
        return Ok(());
    }

    info!("Updating database schema from version {current} to {SCHEMA_VERSION}");
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Failed to start database migration transaction: {e}"))?;
    apply_migrations(&tx, current).map_err(|e| {
        format!("Database migration from version {current} to {SCHEMA_VERSION} failed: {e}")
    })?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(|e| format!("Failed to record database schema version: {e}"))?;
    tx.commit()
        .map_err(|e| format!("Failed to commit database migration: {e}"))?;
    info!("Database migration completed successfully");
    Ok(())
}

/// Apply every migration step newer than `from`. Each step checks the real
/// schema first, so it is safe even if a legacy database already has some
/// of the newer columns.
fn apply_migrations(tx: &Transaction<'_>, from: i64) -> rusqlite::Result<()> {
    if from < 2 {
        add_column_if_missing(tx, "songs", "duration_secs", "INTEGER")?;
        for (column, decl) in SONG_COLUMNS {
            add_column_if_missing(tx, "songs", column, decl)?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_songs_metadata_status
                 ON songs(metadata_status);
             CREATE INDEX IF NOT EXISTS idx_songs_content_hash
                 ON songs(content_hash);
             CREATE INDEX IF NOT EXISTS idx_songs_mb_recording
                 ON songs(musicbrainz_recording_id);",
        )?;
    }
    if from < 3 {
        for (column, decl) in HISTORY_COLUMNS {
            add_column_if_missing(tx, "history", column, decl)?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_history_session_id
                 ON history(session_id);",
        )?;
    }
    if from < 4 {
        add_column_if_missing(tx, "songs", "rating", "INTEGER")?;
    }
    if from < 5 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS smart_playlists (
                 id         INTEGER PRIMARY KEY AUTOINCREMENT,
                 name       TEXT UNIQUE NOT NULL,
                 rules      TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );",
        )?;
    }
    Ok(())
}

/// Databases created before versioning have `user_version = 0`. Infer their
/// version from the columns they already contain; idempotent steps fill in
/// anything that is still missing.
fn infer_legacy_version(conn: &Connection) -> Result<i64, String> {
    let has_all = |table: &str, cols: &[(&str, &str)]| -> Result<bool, String> {
        for (column, _) in cols {
            let exists = column_exists(conn, table, column).map_err(|e| {
                format!("Failed to inspect database schema for {table}.{column}: {e}")
            })?;
            if !exists {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let songs_ready = has_all("songs", SONG_COLUMNS)?;
    let history_ready = has_all("history", HISTORY_COLUMNS)?;
    Ok(if songs_ready && history_ready {
        3
    } else if songs_ready {
        2
    } else {
        1
    })
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    decl: &str,
) -> rusqlite::Result<bool> {
    if column_exists(conn, table, column)? {
        debug!("Column {table}.{column} already present");
        return Ok(false);
    }
    let stmt = format!("ALTER TABLE {table} ADD COLUMN {column} {decl}");
    conn.execute_batch(&stmt)?;
    debug!("Added column {table}.{column}");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Migration must be additive: an old DB with rows keeps its data and
    /// gains every new nullable column.
    #[test]
    fn migration_preserves_existing_rows_and_adds_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE songs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT UNIQUE NOT NULL,
                path TEXT NOT NULL
             );
             CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                song_id INTEGER NOT NULL,
                played_at INTEGER NOT NULL,
                duration_secs_played INTEGER NOT NULL
             );
             INSERT INTO songs (name, path) VALUES ('Old Song', '/tmp/old.mp3');",
        )
        .unwrap();

        migrate(&conn).unwrap();
        // Running twice must also be safe (every daemon start does this).
        migrate(&conn).unwrap();

        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);

        let (id, name): (i64, String) = conn
            .query_row("SELECT id, name FROM songs", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(id, 1);
        assert_eq!(name, "Old Song");

        let mut stmt = conn.prepare("PRAGMA table_info(songs)").unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (column, _) in SONG_COLUMNS {
            assert!(cols.iter().any(|c| c == column), "missing column {column}");
        }
        let cache_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='metadata_cache'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        // The test only created `songs`, so metadata_cache is added by
        // `init_schema`, not `migrate`; verify migrate itself didn't error.
        assert_eq!(cache_exists, 0);
    }

    /// Regression: an older database whose `history` table has no
    /// `session_id` column must migrate without panicking and keep rows.
    #[test]
    fn migration_upgrades_old_history_table_and_preserves_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE songs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT UNIQUE NOT NULL,
                path TEXT NOT NULL,
                duration_secs INTEGER
             );
             CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                song_id INTEGER NOT NULL,
                played_at INTEGER NOT NULL,
                duration_secs_played INTEGER NOT NULL
             );
             INSERT INTO songs (id, name, path, duration_secs)
                 VALUES (1, 'Old Song', '/tmp/old.mp3', 180);
             INSERT INTO history (song_id, played_at, duration_secs_played)
                 VALUES (1, 1700000000, 180);",
        )
        .unwrap();

        init_schema(&conn).unwrap();
        migrate(&conn).unwrap();

        assert!(column_exists(&conn, "history", "session_id").unwrap());
        let (songs, history): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM songs), (SELECT COUNT(*) FROM history)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(songs, 1);
        assert_eq!(history, 1);
    }

    /// A database from a future daemon version must produce a clear error.
    #[test]
    fn migration_rejects_newer_schema_version() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        let err = migrate(&conn).unwrap_err();
        assert!(err.contains("newer than this daemon supports"), "{err}");
    }
}

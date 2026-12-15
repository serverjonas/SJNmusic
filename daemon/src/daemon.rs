use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use log::{debug, error, info, warn};

use crate::{
    audio::spawn_audio_thread,
    auth,
    config::Config,
    db::open_db,
    metadata,
    mpris,
    server::start_server,
    state::{DaemonState, RepeatMode, Song},
};

/// Returns `true` when the bind host is a loopback interface
/// (`127.0.0.1`, `::1`, or the conventional `localhost` string). Used by
/// the startup warning paths to decide whether to alert the operator
/// about exposing the daemon on a network-reachable address.
fn bind_is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "localhost")
}

fn warn_if_publicly_exposed(host: &str, auth_on: bool) {
    if bind_is_loopback(host) {
        return;
    }
    if auth_on {
        warn!(
            "sjnmusicd is listening on {host}; remote peers require the configured bearer token (Authorization: Bearer <token>)"
        );
    } else {
        warn!(
            "sjnmusicd is listening on {host} WITHOUT authentication; anyone on the network can control playback"
        );
        // Mirror the warning to stderr so the operator sees it even
        // when they start the daemon interactively without a log file
        // and without RUST_LOG configured. env_logger's default filter
        // ("info") would already include the warn! above, but historical
        // service-launch recipes often run sjnmusicd via a unit-file
        // and pipe stdout to /dev/null — belt and braces for safety.
        eprintln!(
            "WARNING: sjnmusicd is listening on {host} WITHOUT authentication. \
             Anyone on the network can control playback. \
             Set auth_enabled = true in {} (alongside any auth_token you want to use) to require bearer tokens.",
            crate::paths::config_path(),
        );
    }
}

/// Build the effective bearer-token the HTTP server should use for
/// the lifetime of this process. Behaviour matches the design spec:
///
/// * `auth_enabled = false` ⇒ authentication is off entirely.
///   Token returned is `None`, regardless of any leftover config value.
/// * `auth_enabled = true && auth_token == ""` ⇒ generate a fresh
///   32-byte URL-safe base64 token, persist it to disk so the next
///   startup keeps using the same one, and return it.
/// * `auth_enabled = true && auth_token != ""` ⇒ reuse what the
///   operator already configured. We do NOT validate the token's
///   content (e.g. base64-ness) at boot — if it's malformed,
///   `request_is_authorized` will simply never match and any remote
///   caller will see 401. That's safe: a wrong token != a correct
///   token to a constant-time comparator.
///
/// Returns `Some(token)` when auth is on, `None` otherwise. The
/// caller decides whether to emit startup warnings based on whether
/// the daemon is exposed on a non-loopback address.
fn resolve_auth_token(cfg: &mut Config) -> Option<String> {
    if !cfg.auth_enabled {
        return None;
    }
    if !cfg.auth_token.is_empty() {
        info!(
            "Authentication enabled; using configured auth_token (length {})",
            cfg.auth_token.len()
        );
        return Some(cfg.auth_token.clone());
    }
    let token = auth::generate_token();
    info!(
        "Authentication enabled; generated new auth_token (length {}). Use `sjnmusic --host 127.0.0.1 GET /auth/token` to read it.",
        token.len()
    );
    cfg.auth_token = token.clone();
    match cfg.save() {
        Ok(()) => info!(
            "Persisted new auth_token to {} so restarts keep using the same token.",
            crate::paths::config_path()
        ),
        Err(e) => warn!(
            "Failed to persist new auth_token to {}: {e}. Token will rotate on every restart until the file becomes writable.",
            crate::paths::config_path()
        ),
    }
    Some(token)
}

pub fn run(mut cfg: Config) {
    info!("Starting sjnmusicd");

    let auth_token = resolve_auth_token(&mut cfg);
    warn_if_publicly_exposed(&cfg.server.host, auth_token.is_some());

    // Make the metadata section available to recognition/scan workers
    // before the HTTP server can accept requests.
    metadata::initialize(&cfg.metadata);

    let conn = match open_db() {
        Ok(conn) => conn,
        Err(e) => {
            error!("Database startup failed: {e}");
            eprintln!("ERROR: {e}");
            std::process::exit(1);
        }
    };
    let audio_handle = Arc::new(spawn_audio_thread());

    let default_repeat = RepeatMode::parse(&cfg.library.default_repeat).unwrap_or(RepeatMode::Off);
    let state = Arc::new(Mutex::new(DaemonState::new(
        conn,
        cfg.search.fuzzy_threshold,
        cfg.library.max_queue_size,
        default_repeat,
        audio_handle.clone(),
        cfg.download.search_count,
        cfg.smart.clone(),
    )));

    // HTTP server thread.
    let server_state = state.clone();
    let host = cfg.server.host.clone();
    let port = cfg.server.port;
    let server_handle = thread::Builder::new()
        .name("sjnmusic-http".into())
        .spawn(move || {
            start_server(server_state, &host, port, auth_token);
        });
    if let Err(e) = server_handle {
        error!("Failed to spawn HTTP server thread: {e}");
    }

    // MPRIS / D-Bus integration thread. Exposes pause/play/next/stop and
    // current-track metadata so media keys work even with no GUI attached.
    // We only spawn if the daemon ever binds a session bus, and we don't
    // crash the daemon if no bus is available (e.g. inside a container).
    mpris::spawn(Arc::clone(&state), audio_handle.clone());

    info!("Playback loop ready");

    loop {
        tick(&state);
        thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// One iteration of the playback loop. Pulled out so it can be unit-tested
/// without a sleep or a network server.
///
/// Queue model: `state.current` is detached from `queue` (the song leaves
/// the queue when playback starts), so the tick never removes a queue row
/// at end-of-track. History and repeat rules apply to the song that
/// actually played, and anything queued while a song plays stays put —
/// this is what makes the queue predictable.
///
/// Grace window: the audio engine runs on its own thread; between the tick
/// sending `Play` and the engine flipping `playing = true` there is a short
/// window in which `!playing` says nothing about the track's fate. The tick
/// only concludes "this track ended" once more than `PLAY_GRACE` has passed
/// since the song was promoted (or the engine reports a play failure
/// directly). Reading a single unguarded snapshot here is what previously
/// made the queue jump around unpredictably.
fn tick(state: &Arc<Mutex<DaemonState>>) {
    const PLAY_GRACE: Duration = Duration::from_millis(1500);
    let mut state = state.lock().unwrap();

    // Single snapshot per tick — cheaper (one lock acquisition) and avoids
    // races where the audio thread flips `playing` between two reads.
    let snap = state.audio_handle.snapshot();

    // Remember the last observed playback position so end-of-track can
    // write an accurate history row even though the engine clears its
    // own clock the moment the track ends.
    if snap.playing {
        state.last_elapsed_secs = snap.elapsed_secs();
    }

    let promoted_enough = state
        .promoted_at
        .map(|t| t.elapsed() >= PLAY_GRACE)
        .unwrap_or(true);

    // End-of-track / failed-play handling. Only decided once the engine
    // has settled (`audio_pending_play == false`) AND the grace window has
    // elapsed since the song was promoted.
    if state.current.is_some()
        && !snap.playing
        && !snap.audio_pending_play
        && promoted_enough
    {
        let prev = state.current.take();
        if let Some(p) = prev {
            if snap.last_play_failed {
                warn!("audio: {} failed to play (setup error) — moving on", p.name);
                // No history (never heard) and no repeat rules: re-queueing
                // a broken file under repeat-one/all would retry it in a
                // hot loop forever.
            } else {
                let played_secs = state.last_elapsed_secs;
                debug!("Playback finished for {} (~{played_secs:.1}s)", p.name);
                state.record_finished_track(&p);
                // Smart manages its own rolling queue; repeat modes are for
                // the ordinary queue modes and must not fight it.
                if !state.smart.active {
                    apply_repeat_after_end(&mut state, &p);
                }
            }
        }
    }

    // Start the next song if the queue has one and the audio engine is
    // idle (idle = not playing AND not mid-setup).
    if !state.queue.is_empty()
        && !snap.playing
        && !snap.audio_pending_play
        && state.current.is_none()
    {
        state.promote_next();
    }
}

/// Apply repeat-mode rules after a track has ended. The song already left
/// the queue when it started playing; repeat-one appends it at the tail and
/// repeat-all refills from the cycle snapshot once the queue has drained.
///
/// Note: the cycle snapshot is intentionally NOT refreshed here. It only
/// changes when the user mutates the queue (play, add, shuffle, playlist
/// load, …). Refreshing it on every natural end used to shrink the snapshot
/// down to the last remaining song, so "repeat all" eventually looped just
/// one track instead of the whole queue.
fn apply_repeat_after_end(state: &mut DaemonState, prev: &Song) {
    match state.repeat_mode {
        RepeatMode::Off => {
            // `cycle_snapshot` is unused for Off; no need to update it.
        }
        RepeatMode::One => {
            state.queue.push(prev.clone());
            if let Err(e) = append_queue_row(state, prev.id) {
                warn!("failed to re-queue {} for repeat-one: {e}", prev.name);
            }
            state.cycle_snapshot = state.queue.clone();
        }
        RepeatMode::All => {
            if state.queue.is_empty() && !state.cycle_snapshot.is_empty() {
                info!(
                    "Repeat-all: refilling queue from snapshot ({} songs)",
                    state.cycle_snapshot.len()
                );
                let snapshot = state.cycle_snapshot.clone();
                if let Err(e) = refill_queue(state, &snapshot) {
                    warn!("failed to refill queue for repeat-all: {e}");
                }
                state.queue = snapshot;
            }
        }
    }
}

fn append_queue_row(state: &DaemonState, song_id: i64) -> rusqlite::Result<()> {
    let conn = state.conn.lock().unwrap();
    let next: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(position), 0) + 1 FROM queue",
            [],
            |row| row.get(0),
        )
        .unwrap_or(1);
    conn.execute(
        "INSERT INTO queue (position, song_id) VALUES (?1, ?2)",
        rusqlite::params![next, song_id],
    )?;
    Ok(())
}

fn refill_queue(state: &DaemonState, snapshot: &[Song]) -> rusqlite::Result<()> {
    let conn = state.conn.lock().unwrap();
    conn.execute("DELETE FROM queue", [])?;
    for s in snapshot {
        let next: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM queue",
                [],
                |row| row.get(0),
            )
            .unwrap_or(1);
        conn.execute(
            "INSERT INTO queue (position, song_id) VALUES (?1, ?2)",
            rusqlite::params![next, s.id],
        )?;
    }
    Ok(())
}

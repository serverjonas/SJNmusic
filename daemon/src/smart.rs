//! Adaptive Smart playback engine.
//!
//! Responsibilities are kept in separate layers:
//! - `ListeningEvent` is the persistent record of one playback outcome.
//! - `write_event` / `load_events` store and restore events in the existing
//!   `history` table (same SQLite database as the rest of the analytics).
//! - `event_utility` / `compute_percentage` turn an event into a score delta.
//! - `SmartEngine` keeps an in-memory incremental preference cache, separates
//!   current-session and historical contributions, and selects tracks.
//!
//! The engine contains no I/O of its own except the two SQL helpers, so it can
//! be tested directly and is shared by every playback mode and interface.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use log::warn;
use rand::Rng;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::config::SmartConfig;
use crate::state::Song;

/// One persistent listening outcome. Stored in `history` alongside the legacy
/// columns so `/history` and `/stats` keep working unchanged.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListeningEvent {
    pub song_id: i64,
    pub timestamp: i64,
    pub session_id: String,
    pub listened_secs: f64,
    pub track_duration_secs: f64,
    pub percentage_listened: f64,
    pub completed: bool,
    pub skipped: bool,
    pub skip_position_secs: Option<f64>,
}

/// Per-track aggregate used by the incremental preference cache.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TrackStats {
    pub plays: u64,
    pub completed_plays: u64,
    pub skips: u64,
    pub total_listened_secs: f64,
    /// Decayed sum of utilities from older sessions / non-Smart playback.
    pub historical_score: f64,
    /// Raw utility sum for the active Smart session (multiplied by
    /// `SmartConfig::session_weight` when scoring).
    pub session_score: f64,
    pub last_played_at: Option<i64>,
}

/// Fraction of the track that was actually listened to, clamped to [0, 1].
/// A naturally completed track counts as fully listened even when the tick's
/// clock sampled slightly less than the exact duration.
pub fn compute_percentage(
    listened_secs: f64,
    track_duration_secs: f64,
    completed: bool,
) -> f64 {
    // A natural finish means the whole track was heard, even if the tick's
    // elapsed counter sampled slightly less than the exact duration.
    if completed {
        return 1.0;
    }
    let listened = listened_secs.max(0.0);
    if track_duration_secs <= 0.0 || !track_duration_secs.is_finite() {
        return 0.0;
    }
    (listened / track_duration_secs).clamp(0.0, 1.0)
}

/// Utility of one listening event in [-skip_penalty, complete_bonus].
/// - Completing a track is positive.
/// - Skipping early is strongly negative.
/// - Skipping near the end is only lightly negative because the curve
///   `(1 - pct) ^ skip_curve` shrinks quickly as `pct` approaches 1.
pub fn event_utility(event: &ListeningEvent, cfg: &SmartConfig) -> f64 {
    let pct = event.percentage_listened.clamp(0.0, 1.0);
    if event.completed {
        return cfg.complete_bonus;
    }
    let remaining = (1.0 - pct).max(0.0);
    let penalty = cfg.skip_penalty * remaining.powf(cfg.skip_curve.max(0.1));
    if event.skipped {
        -penalty
    } else {
        // Partial listen that neither completed nor was explicitly skipped:
        // give partial credit, with the same late-listen protection.
        cfg.complete_bonus * pct - 0.5 * penalty
    }
}

/// Persistent event writers/readers on the existing `history` table.
pub fn write_event(conn: &Connection, event: &ListeningEvent) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO history (
             song_id, played_at, duration_secs_played, session_id,
             track_duration_secs, percentage_listened, completed,
             skipped, skip_position_secs
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            event.song_id,
            event.timestamp,
            event.listened_secs.max(0.0).round() as i64,
            event.session_id,
            event.track_duration_secs.max(0.0),
            event.percentage_listened.clamp(0.0, 1.0),
            if event.completed { 1i64 } else { 0i64 },
            if event.skipped { 1i64 } else { 0i64 },
            event.skip_position_secs,
        ],
    )?;
    Ok(())
}

/// Load every listening event in chronological order, tolerating legacy rows
/// created before the Smart columns existed.
pub fn load_events(conn: &Connection) -> Vec<ListeningEvent> {
    let mut stmt = match conn.prepare(
        "SELECT song_id, played_at, duration_secs_played, session_id,
                track_duration_secs, percentage_listened, completed,
                skipped, skip_position_secs
         FROM history
         ORDER BY played_at ASC, id ASC",
    ) {
        Ok(s) => s,
        Err(e) => {
            warn!("smart: could not load listening history: {e}");
            return Vec::new();
        }
    };
    stmt.query_map([], |row| {
        let song_id: i64 = row.get(0)?;
        let timestamp: i64 = row.get(1)?;
        let listened_i: i64 = row.get::<_, Option<i64>>(2).unwrap_or(None).unwrap_or(0);
        let listened = listened_i as f64;
        let session_id: String = row
            .get::<_, Option<String>>(3)
            .unwrap_or(None)
            .unwrap_or_else(|| "legacy".to_string());
        let track_duration: f64 = row
            .get::<_, Option<f64>>(4)
            .unwrap_or(None)
            .unwrap_or(0.0);
        let skipped = row
            .get::<_, Option<i64>>(7)
            .unwrap_or(None)
            .unwrap_or(0)
            != 0;
        let completed = row
            .get::<_, Option<i64>>(6)
            .unwrap_or(None)
            .map(|v| v != 0)
            .unwrap_or(!skipped);
        let percentage = row
            .get::<_, Option<f64>>(5)
            .unwrap_or(None)
            .unwrap_or_else(|| compute_percentage(listened, track_duration, completed))
            .clamp(0.0, 1.0);
        let skip_position: Option<f64> = row
            .get::<_, Option<f64>>(8)
            .unwrap_or(None)
            .or(if skipped { Some(listened) } else { None });
        Ok(ListeningEvent {
            song_id,
            timestamp,
            session_id,
            listened_secs: listened,
            track_duration_secs: track_duration,
            percentage_listened: percentage,
            completed,
            skipped,
            skip_position_secs: skip_position,
        })
    })
    .map(|it| it.filter_map(Result::ok).collect())
    .unwrap_or_default()
}

/// In-memory adaptive model. `DaemonState` owns exactly one instance, so only
/// one component ever manages the Smart queue.
pub struct SmartEngine {
    pub cfg: SmartConfig,
    pub stats: HashMap<i64, TrackStats>,
    pub session_id: Option<String>,
    pub active: bool,
    /// Distinct song ids, most recently played first. Used for the last-N
    /// preference and for least-recently-played fallback ordering.
    pub recent_played: Vec<i64>,
}

impl SmartEngine {
    pub fn new(cfg: SmartConfig) -> Self {
        Self {
            cfg,
            stats: HashMap::new(),
            session_id: None,
            active: false,
            recent_played: Vec::new(),
        }
    }

    /// Build the cache from all persisted history. Called once at daemon
    /// startup; later updates are incremental.
    pub fn load_events(&mut self, events: &[ListeningEvent], now: i64) {
        self.stats.clear();
        self.recent_played.clear();
        for e in events {
            self.note_metadata(e);
            let utility = event_utility(e, &self.cfg);
            let age_days = ((now - e.timestamp).max(0) as f64) / 86_400.0;
            let decay = 0.5_f64.powf(age_days / self.cfg.history_half_life_days.max(0.1));
            let st = self.stats.entry(e.song_id).or_default();
            st.historical_score += utility * decay;
        }
    }

    /// Start a new Smart session. Any previous session is folded into history.
    pub fn start_session(&mut self, session_id: String) {
        if self.active {
            self.stop_session();
        }
        for st in self.stats.values_mut() {
            st.session_score = 0.0;
        }
        self.session_id = Some(session_id);
        self.active = true;
    }

    /// End the active Smart session without discarding its learning: the
    /// session utility is merged into the historical score.
    pub fn stop_session(&mut self) {
        for st in self.stats.values_mut() {
            st.historical_score += st.session_score;
            st.session_score = 0.0;
        }
        self.active = false;
        self.session_id = None;
    }

    fn note_metadata(&mut self, e: &ListeningEvent) {
        if let Some(pos) = self.recent_played.iter().position(|id| *id == e.song_id) {
            self.recent_played.remove(pos);
        }
        self.recent_played.insert(0, e.song_id);
        if self.recent_played.len() > 200 {
            self.recent_played.truncate(200);
        }
        let st = self.stats.entry(e.song_id).or_default();
        st.plays += 1;
        if e.completed {
            st.completed_plays += 1;
        }
        if e.skipped {
            st.skips += 1;
        }
        st.total_listened_secs += e.listened_secs.max(0.0);
        st.last_played_at = Some(
            st.last_played_at
                .map(|t| t.max(e.timestamp))
                .unwrap_or(e.timestamp),
        );
    }

    /// Apply one new listening event incrementally. Events from the active
    /// Smart session go into the heavily weighted session bucket; events from
    /// other modes/sessions update historical preference immediately.
    pub fn apply_event(&mut self, event: &ListeningEvent, now: i64) {
        self.note_metadata(event);
        let utility = event_utility(event, &self.cfg);
        let in_active_session =
            self.active && self.session_id.as_deref() == Some(event.session_id.as_str());
        let st = self.stats.entry(event.song_id).or_default();
        if in_active_session {
            st.session_score += utility;
        } else {
            let age_days = ((now - event.timestamp).max(0) as f64) / 86_400.0;
            let decay = 0.5_f64.powf(age_days / self.cfg.history_half_life_days.max(0.1));
            st.historical_score += utility * decay;
        }
    }

    /// Preference score for one track. Current-session behavior is multiplied
    /// by `session_weight`, which is much larger than the historical decay of
    /// an old event, so Smart can change direction quickly.
    pub fn score(&self, song_id: i64, now: i64) -> f64 {
        let cfg = &self.cfg;
        let Some(st) = self.stats.get(&song_id) else {
            return cfg.new_track_bonus;
        };
        let mut score = st.historical_score + cfg.session_weight * st.session_score;
        if st.plays > 0 {
            score += cfg.repeat_bonus * (st.plays as f64).ln_1p();
            if let Some(last) = st.last_played_at {
                let days = ((now - last).max(0) as f64) / 86_400.0;
                score += cfg.recency_bonus * (days / cfg.recency_days.max(0.1)).min(1.0);
            }
        } else {
            score += cfg.new_track_bonus;
        }
        score
    }

    fn recent_position(&self, song_id: i64, current_id: Option<i64>) -> usize {
        if current_id == Some(song_id) {
            return 0;
        }
        self.recent_played
            .iter()
            .position(|id| *id == song_id)
            .map(|i| i + 1)
            .unwrap_or(self.recent_played.len() + 1)
    }

    /// Pick one track with weighted random sampling.
    ///
    /// Fallback strategy:
    /// 1. Exclude everything already in the queue and the current track.
    /// 2. Prefer tracks outside the last `recent_window` played tracks.
    /// 3. If none remain, allow recent tracks and weight older ones higher.
    /// 4. If the library has no candidate at all, return `None`.
    pub fn sample_next<R: Rng + ?Sized>(
        &self,
        songs: &[Song],
        exclude: &HashSet<i64>,
        current_id: Option<i64>,
        rng: &mut R,
    ) -> Option<Song> {
        let candidates: Vec<&Song> = songs
            .iter()
            .filter(|s| !exclude.contains(&s.id))
            .collect();
        if candidates.is_empty() {
            return None;
        }

        let mut recent_set: HashSet<i64> = self
            .recent_played
            .iter()
            .take(self.cfg.recent_window)
            .copied()
            .collect();
        if let Some(cid) = current_id {
            recent_set.insert(cid);
        }
        let fresh: Vec<&Song> = candidates
            .iter()
            .copied()
            .filter(|s| !recent_set.contains(&s.id))
            .collect();
        let use_fresh = !fresh.is_empty();
        let pool = if use_fresh { fresh } else { candidates };

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let temp = self.cfg.temperature.max(0.05);
        let floor = self.cfg.exploration.max(0.01);

        let mut weights = Vec::with_capacity(pool.len());
        let mut total = 0.0;
        for song in &pool {
            let raw = self.score(song.id, now).clamp(-6.0, 6.0);
            let mut w = (raw / temp).exp();
            if !w.is_finite() || w < 0.0 {
                w = 1.0;
            }
            // Users' star ratings nudge the weight: 5 stars ~1.4x, 1 star
            // ~0.6x, unrated stays 1.0x.
            if let Some(r) = song.rating {
                w *= (1.0 + 0.2 * (r.clamp(0, 5) as f64 - 3.0)).max(0.05);
            }
            w += floor;
            if !use_fresh {
                let pos = self.recent_position(song.id, current_id);
                w *= 1.0 + pos as f64 * 0.75;
            }
            weights.push(w);
            total += w;
        }
        if total <= 0.0 || !total.is_finite() {
            return Some(pool[rng.gen_range(0..pool.len())].clone());
        }
        let mut pick = rng.gen_range(0.0..total);
        for (i, w) in weights.iter().enumerate() {
            pick -= *w;
            if pick <= 0.0 {
                return Some(pool[i].clone());
            }
        }
        pool.last().map(|s| (*s).clone())
    }

    /// Ensure the queue is duplicate-free and has `queue_size` upcoming
    /// tracks whenever enough eligible songs exist.
    pub fn fill_queue<R: Rng + ?Sized>(
        &self,
        songs: &[Song],
        queue: &mut Vec<Song>,
        current_id: Option<i64>,
        rng: &mut R,
    ) {
        queue.retain(|s| Some(s.id) != current_id);
        let mut seen = HashSet::new();
        queue.retain(|s| seen.insert(s.id));
        let target = self.cfg.queue_size.max(1);
        while queue.len() < target {
            let mut exclude: HashSet<i64> = queue.iter().map(|s| s.id).collect();
            if let Some(cid) = current_id {
                exclude.insert(cid);
            }
            match self.sample_next(songs, &exclude, current_id, rng) {
                Some(song) => queue.push(song),
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SmartConfig;
    use crate::db;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    fn songs(n: i64) -> Vec<Song> {
        (1..=n)
            .map(|id| Song {
                id,
                name: format!("Song {id}"),
                path: format!("/tmp/{id}.mp3"),
                duration_secs: Some(120.0),
                ..Default::default()
            })
            .collect()
    }

    fn ev(
        song_id: i64,
        session: &str,
        listened: f64,
        duration: f64,
        completed: bool,
        skipped: bool,
    ) -> ListeningEvent {
        ListeningEvent {
            song_id,
            timestamp: 1_700_000_000,
            session_id: session.to_string(),
            listened_secs: listened,
            track_duration_secs: duration,
            percentage_listened: compute_percentage(listened, duration, completed),
            completed,
            skipped,
            skip_position_secs: if skipped { Some(listened) } else { None },
        }
    }

    #[test]
    fn initial_queue_is_five_unique_tracks() {
        let engine = SmartEngine::new(SmartConfig::default());
        let lib = songs(20);
        let mut queue = Vec::new();
        let mut rng = StdRng::seed_from_u64(7);
        engine.fill_queue(&lib, &mut queue, None, &mut rng);
        assert_eq!(queue.len(), 5);
        let ids: HashSet<i64> = queue.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 5);
    }

    #[test]
    fn queue_replenishes_after_completion_and_skip() {
        let engine = SmartEngine::new(SmartConfig::default());
        let lib = songs(20);
        let mut rng = StdRng::seed_from_u64(11);
        let mut queue = Vec::new();
        engine.fill_queue(&lib, &mut queue, None, &mut rng);
        // Natural completion: head becomes current, leaves the upcoming queue.
        let head = queue.remove(0);
        engine.fill_queue(&lib, &mut queue, Some(head.id), &mut rng);
        assert_eq!(queue.len(), 5);
        assert!(queue.iter().all(|s| s.id != head.id));
        assert_eq!(
            queue.iter().map(|s| s.id).collect::<HashSet<_>>().len(),
            5
        );
        // Skip: same replenishment path.
        let skipped = queue.remove(0);
        engine.fill_queue(&lib, &mut queue, Some(skipped.id), &mut rng);
        assert_eq!(queue.len(), 5);
        assert!(queue.iter().all(|s| s.id != skipped.id));
    }

    #[test]
    fn percentage_listened_is_evaluated_correctly() {
        assert!((compute_percentage(30.0, 120.0, false) - 0.25).abs() < 1e-9);
        assert_eq!(compute_percentage(120.0, 120.0, true), 1.0);
        assert_eq!(compute_percentage(60.0, 0.0, true), 1.0);
        assert_eq!(compute_percentage(60.0, 0.0, false), 0.0);
        assert_eq!(compute_percentage(200.0, 120.0, false), 1.0);
    }

    #[test]
    fn late_skip_is_much_less_negative_than_early_skip() {
        let cfg = SmartConfig::default();
        let early = ev(1, "s", 2.0, 120.0, false, true);
        let late = ev(1, "s", 114.0, 120.0, false, true);
        let complete = ev(1, "s", 120.0, 120.0, true, false);
        let early_u = event_utility(&early, &cfg);
        let late_u = event_utility(&late, &cfg);
        let complete_u = event_utility(&complete, &cfg);
        assert!(early_u <= -0.9);
        assert!(late_u > -0.05);
        assert!(late_u > early_u);
        assert!(complete_u > 0.0);
    }

    #[test]
    fn current_session_outweighs_history() {
        let mut cfg = SmartConfig::default();
        cfg.session_weight = 8.0;
        let mut engine = SmartEngine::new(cfg);
        let now = 1_700_100_000;
        // Track 1: three historical completions spread over 90 days.
        for (i, age) in [30i64, 60, 90].iter().enumerate() {
            let mut e = ev(1, &format!("old{i}"), 120.0, 120.0, true, false);
            e.timestamp = now - age * 86_400;
            engine.apply_event(&e, now);
        }
        // Current session: user skips track 1 early and completes track 2.
        engine.start_session("current".into());
        let mut skip1 = ev(1, "current", 3.0, 120.0, false, true);
        skip1.timestamp = now;
        engine.apply_event(&skip1, now);
        let mut play2 = ev(2, "current", 120.0, 120.0, true, false);
        play2.timestamp = now;
        engine.apply_event(&play2, now);
        assert!(engine.score(2, now) > engine.score(1, now));

        // Same history for two tracks; only one has a current-session play.
        let mut engine2 = SmartEngine::new(SmartConfig::default());
        for id in [10i64, 11] {
            let mut e = ev(id, "old", 120.0, 120.0, true, false);
            e.timestamp = now - 200 * 86_400;
            engine2.apply_event(&e, now);
        }
        engine2.start_session("current".into());
        let mut e11 = ev(11, "current", 120.0, 120.0, true, false);
        e11.timestamp = now;
        engine2.apply_event(&e11, now);
        let diff = engine2.score(11, now) - engine2.score(10, now);
        assert!(diff > 5.0, "session event should dominate: diff={diff}");
    }

    #[test]
    fn history_survives_reload_from_existing_history_table() {
        let conn = Connection::open_in_memory().unwrap();
        db::init_schema(&conn).unwrap();
        db::migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO songs (id, name, path) VALUES (1, 'A', '/a.mp3'), (2, 'B', '/b.mp3')",
            [],
        )
        .unwrap();
        let now = 1_700_000_000i64;
        let mut a = ev(1, "s1", 120.0, 120.0, true, false);
        a.timestamp = now - 10;
        let mut b = ev(2, "s1", 1.0, 120.0, false, true);
        b.timestamp = now - 5;
        write_event(&conn, &a).unwrap();
        write_event(&conn, &b).unwrap();

        let loaded = load_events(&conn);
        assert_eq!(loaded.len(), 2);
        let mut engine = SmartEngine::new(SmartConfig::default());
        engine.load_events(&loaded, now);
        assert!(engine.score(1, now) > engine.score(2, now));
        assert_eq!(engine.stats.get(&1).unwrap().completed_plays, 1);
        assert_eq!(engine.stats.get(&2).unwrap().skips, 1);
    }

    #[test]
    fn queue_never_contains_duplicates() {
        let engine = SmartEngine::new(SmartConfig::default());
        let lib = songs(3);
        let mut queue = Vec::new();
        let mut rng = StdRng::seed_from_u64(3);
        engine.fill_queue(&lib, &mut queue, None, &mut rng);
        assert_eq!(queue.len(), 3);
        let ids: HashSet<i64> = queue.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 3);
        // Inserting a duplicate manually must be cleaned up on refill.
        let dup = queue[0].clone();
        queue.push(dup);
        engine.fill_queue(&lib, &mut queue, None, &mut rng);
        assert_eq!(queue.iter().map(|s| s.id).collect::<HashSet<_>>().len(), 3);
    }

    #[test]
    fn avoids_last_twenty_played_when_possible() {
        let mut engine = SmartEngine::new(SmartConfig::default());
        // Library of 30; tracks 1..=20 were the last 20 played.
        engine.recent_played = (1..=20).rev().collect();
        let lib = songs(30);
        let mut queue = Vec::new();
        let mut rng = StdRng::seed_from_u64(5);
        engine.fill_queue(&lib, &mut queue, None, &mut rng);
        assert_eq!(queue.len(), 5);
        for s in &queue {
            assert!(s.id > 20, "recent track {} was selected", s.id);
        }
    }

    #[test]
    fn small_library_falls_back_gracefully() {
        let mut engine = SmartEngine::new(SmartConfig::default());
        // 8 tracks, last 5 played => only 3 fresh. Queue must still fill to 5
        // by reusing recent tracks, without duplicates.
        engine.recent_played = vec![5, 4, 3, 2, 1];
        let lib = songs(8);
        let mut queue = Vec::new();
        let mut rng = StdRng::seed_from_u64(9);
        engine.fill_queue(&lib, &mut queue, None, &mut rng);
        assert_eq!(queue.len(), 5);
        assert_eq!(queue.iter().map(|s| s.id).collect::<HashSet<_>>().len(), 5);
        // The fresh tracks should be chosen before recent ones.
        let fresh_count = queue.iter().filter(|s| s.id > 5).count();
        assert_eq!(fresh_count, 3);
    }

    #[test]
    fn state_records_completion_and_skip_events() {
        use crate::audio::spawn_audio_thread;
        use crate::state::{DaemonState, RepeatMode};
        use std::sync::Arc;

        let conn = Connection::open_in_memory().unwrap();
        db::init_schema(&conn).unwrap();
        db::migrate(&conn).unwrap();
        for id in 1..=12 {
            conn.execute(
                "INSERT INTO songs (id, name, path, duration_secs) VALUES (?1, ?2, ?3, 180)",
                params![id, format!("Song {id}"), format!("/tmp/{id}.mp3")],
            )
            .unwrap();
        }
        let audio = Arc::new(spawn_audio_thread());
        let mut state = DaemonState::new(
            conn,
            0.65,
            0,
            RepeatMode::Off,
            audio,
            3,
            SmartConfig::default(),
        );
        state.start_smart().unwrap();
        let first = state.promote_next().unwrap();
        assert_eq!(state.queue.len(), 5);
        state.record_finished_track(&first);
        assert_eq!(state.queue.len(), 5);
        assert_eq!(
            state.queue.iter().map(|s| s.id).collect::<HashSet<_>>().len(),
            5
        );
        // Next promoted track is skipped.
        let second = state.promote_next().unwrap();
        state.skip().unwrap();
        assert_eq!(state.queue.len(), 5);
        let events = {
            let conn = state.conn.lock().unwrap();
            load_events(&conn)
        };
        assert_eq!(events.len(), 2);
        assert!(events.iter().any(|e| e.song_id == first.id && e.completed));
        assert!(events.iter().any(|e| e.song_id == second.id && e.skipped));
        // A skip event that just started has listened percentage 0.
        let skipped = events.iter().find(|e| e.song_id == second.id).unwrap();
        assert_eq!(skipped.percentage_listened, 0.0);
        let json = serde_json::to_value(state.smart_status()).unwrap();
        assert_eq!(json["mode"], "smart");
        assert_eq!(json["queue"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn smart_state_switches_modes_and_persists_queue() {
        use crate::audio::spawn_audio_thread;
        use crate::state::{DaemonState, RepeatMode};
        use std::sync::Arc;

        let conn = Connection::open_in_memory().unwrap();
        db::init_schema(&conn).unwrap();
        db::migrate(&conn).unwrap();
        for id in 1..=12 {
            conn.execute(
                "INSERT INTO songs (id, name, path, duration_secs) VALUES (?1, ?2, ?3, 180)",
                params![id, format!("Song {id}"), format!("/tmp/{id}.mp3")],
            )
            .unwrap();
        }
        let audio = Arc::new(spawn_audio_thread());
        let mut state = DaemonState::new(
            conn,
            0.65,
            0,
            RepeatMode::Off,
            audio,
            3,
            SmartConfig::default(),
        );
        let status = state.start_smart().unwrap();
        assert!(status.active);
        assert_eq!(status.mode, "smart");
        assert_eq!(status.queue.len(), 5);
        assert_eq!(
            status.queue.iter().map(|s| s.id).collect::<HashSet<_>>().len(),
            5
        );
        // Switching to Play All stops Smart cleanly.
        let n = state.play_all_random().unwrap();
        assert_eq!(n, 12);
        assert!(!state.smart.active);
        assert_eq!(state.smart_status().mode, "normal");
        // Re-activating Smart starts a fresh 5-track rolling queue.
        let again = state.start_smart().unwrap();
        assert!(again.active);
        assert_eq!(again.queue.len(), 5);
        // Stopping Smart leaves the queue usable in normal mode.
        let stopped = state.stop_smart();
        assert!(!stopped.active);
        assert_eq!(stopped.mode, "normal");
    }

    #[test]
    fn stopping_and_restarting_session_preserves_learning() {
        let mut engine = SmartEngine::new(SmartConfig::default());
        let now = 1_700_000_000;
        engine.start_session("s1".into());
        assert!(engine.active);
        engine.apply_event(&ev(1, "s1", 120.0, 120.0, true, false), now);
        assert!(engine.score(1, now) > 0.0);
        engine.stop_session();
        assert!(!engine.active);
        assert!(engine.session_id.is_none());
        // Session score was folded into historical, not discarded.
        let st = engine.stats.get(&1).unwrap();
        assert_eq!(st.session_score, 0.0);
        assert!(st.historical_score > 0.0);
        // A new session starts clean and still sees old preference.
        engine.start_session("s2".into());
        assert_eq!(engine.stats.get(&1).unwrap().session_score, 0.0);
        assert!(engine.score(1, now) > 0.0);
    }
}

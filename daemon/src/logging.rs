//! Daily file logging.
//!
//! Writes every log record to `~/.sjn/music/logs/<YYYY-MM-DD>.log` and every
//! warning/error also to `~/.sjn/music/logs/<YYYY-MM-DD>_errors.log`. Files
//! are opened in append mode, so a restart on the same day extends the same
//! file instead of replacing it. The date is local time; at midnight the
//! logger switches to the new day's files automatically.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::sync::Mutex;

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::paths;

struct LogState {
    date: String,
    main: Option<File>,
    errors: Option<File>,
}

struct FileLogger {
    level: LevelFilter,
    state: Mutex<LogState>,
}

/// Local date (`YYYY-MM-DD`) and local timestamp (`YYYY-MM-DD HH:MM:SS`).
fn local_now() -> (String, String) {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    unsafe {
        libc::localtime_r(&now, &mut tm);
    }
    let date = format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    );
    let stamp = format!(
        "{date} {:02}:{:02}:{:02}",
        tm.tm_hour, tm.tm_min, tm.tm_sec
    );
    (date, stamp)
}

fn open_append(path: &std::path::Path) -> Option<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

impl FileLogger {
    fn ensure_files<'a>(&self, state: &'a mut LogState, date: &str) -> (&'a mut Option<File>, &'a mut Option<File>) {
        if state.date != date {
            let dir = paths::logs_dir();
            let _ = fs::create_dir_all(&dir);
            state.date = date.to_string();
            state.main = open_append(&dir.join(format!("{date}.log")));
            state.errors = open_append(&dir.join(format!("{date}_errors.log")));
        }
        (&mut state.main, &mut state.errors)
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let (date, stamp) = local_now();
        let line = format!(
            "{stamp} [{}] {}: {}\n",
            record.level(),
            record.target(),
            record.args()
        );

        // Keep the old stderr behaviour so interactive starts still show logs.
        let _ = std::io::stderr().write_all(line.as_bytes());

        let is_error = record.level() <= Level::Warn;
        let mut state = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let (main, errors) = self.ensure_files(&mut state, &date);
        if let Some(f) = main.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
        if is_error {
            if let Some(f) = errors.as_mut() {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }

    fn flush(&self) {
        let mut state = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(f) = state.main.as_mut() {
            let _ = f.flush();
        }
        if let Some(f) = state.errors.as_mut() {
            let _ = f.flush();
        }
    }
}

/// Install the global file logger. Safe to call once at daemon startup.
pub fn init(level: LevelFilter) {
    let logger = FileLogger {
        level,
        state: Mutex::new(LogState {
            date: String::new(),
            main: None,
            errors: None,
        }),
    };
    log::set_max_level(level);
    if log::set_boxed_logger(Box::new(logger)).is_err() {
        return;
    }
    log::info!("Logging to {}", paths::logs_dir().display());
}

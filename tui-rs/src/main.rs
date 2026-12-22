//! Entry point for the keyboard-only sjnmusic TUI.
//! Reads saved host/port (or env vars), starts the poll worker, and runs the
//! event loop: draw, wait for a key, repeat. Mouse capture is never enabled.

mod app;
mod daemon;
mod ui;

use std::env;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

use crate::app::{App, Snapshot, spawn_poll_worker};
use crate::daemon::DaemonClient;

fn main() -> io::Result<()> {
    let env_host = env::var("SJNMUSIC_HOST").ok();
    let env_port = env::var("SJNMUSIC_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(14567);
    let (host, port) = app::load_settings().unwrap_or_else(|| {
        (
            env_host.unwrap_or_else(|| "127.0.0.1".to_string()),
            env_port,
        )
    });

    let client = DaemonClient::new(&host, port);
    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    spawn_poll_worker(client.clone(), snapshot.clone());

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = App::new(client, host, port, snapshot);
    state.enter_view();

    let result = run(&mut terminal, &mut state);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}

fn run(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> io::Result<()> {
    loop {
        app.drain_msgs();
        terminal.draw(|f| ui::render(f, app))?;
        if event::poll(Duration::from_millis(80))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press && app.on_key(key) {
                    break;
                }
            }
        }
    }
    Ok(())
}

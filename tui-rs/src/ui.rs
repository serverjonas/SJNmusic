//! Rendering for every view: tab bar, view body, now-playing line and footer.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs};

use crate::app::{App, InputKind, StatusKind, View};
use crate::daemon::{DownloadJob, mmss};

pub fn render(f: &mut Frame, app: &App) {
    let area = f.area();
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(area);

    let titles: Vec<Line> = View::ALL.iter().map(|v| Line::from(v.title())).collect();
    let tabs = Tabs::new(titles)
        .select(app.view.index())
        .divider(" | ")
        .highlight_style(
            Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::REVERSED),
        );
    f.render_widget(tabs, chunks[0]);

    match app.view {
        View::Library => render_library(f, app, chunks[1]),
        View::Queue => render_queue(f, app, chunks[1]),
        View::Playlists => render_playlists(f, app, chunks[1]),
        View::Search => render_search(f, app, chunks[1]),
        View::Downloads => render_downloads(f, app, chunks[1]),
        View::History => render_history(f, app, chunks[1]),
        View::Stats => render_stats(f, app, chunks[1]),
        View::Settings => render_settings(f, app, chunks[1]),
    }

    render_now_playing(f, app, chunks[2]);
    render_footer(f, app, chunks[3]);
}

fn draw_list(
    f: &mut Frame,
    area: Rect,
    title: String,
    items: Vec<String>,
    sel: usize,
    has_selection: bool,
) {
    let list_items: Vec<ListItem> = items.into_iter().map(ListItem::new).collect();
    let block = Block::new().borders(Borders::TOP).title(title);
    let list = List::new(list_items)
        .block(block)
        .highlight_symbol("> ")
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default();
    if has_selection {
        state.select(Some(sel));
    }
    f.render_stateful_widget(list, area, &mut state);
}

fn trunc(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn song_line(song: &crate::daemon::Song) -> String {
    let artist = song.artist.as_deref().unwrap_or("");
    format!(
        "{:<50} {:<22} {:>6}",
        trunc(&song.name, 50),
        trunc(artist, 22),
        mmss(song.duration_secs.unwrap_or(0.0))
    )
}

fn render_library(f: &mut Frame, app: &App, area: Rect) {
    let idxs = app.song_indices();
    let filter = &app.filters[View::Library.index()];
    let mut title = format!("Library — {} songs", idxs.len());
    if app.lib_loading {
        title.push_str(" (loading…)");
    }
    if !filter.is_empty() {
        title.push_str(&format!("  filter: {}", filter));
    }
    if idxs.is_empty() {
        let msg = if app.lib_loading || !app.lib_loaded {
            if app.lib_loading {
                "Loading library…"
            } else {
                "Press r to load the library"
            }
        } else if filter.is_empty() {
            "No songs in the library"
        } else {
            "No songs match the filter"
        };
        draw_list(f, area, title, vec![msg.to_string()], 0, false);
        return;
    }
    let items: Vec<String> = idxs
        .iter()
        .filter_map(|i| app.songs.get(*i))
        .map(song_line)
        .collect();
    draw_list(f, area, title, items, app.sel(), true);
}

fn render_queue(f: &mut Frame, app: &App, area: Rect) {
    let snap = app.queue_snapshot();
    let (queue, mode, repeat) = match &snap {
        Some(q) => {
            let mode = if q.mode.is_empty() {
                "-".to_string()
            } else {
                q.mode.clone()
            };
            let repeat = if q.repeat.is_empty() {
                "-".to_string()
            } else {
                q.repeat.clone()
            };
            (q.queue.clone(), mode, repeat)
        }
        None => (Vec::new(), "-".to_string(), "-".to_string()),
    };
    let title = format!(
        "Queue — {} upcoming  (mode: {}, repeat: {})",
        queue.len(),
        mode,
        repeat
    );
    if queue.is_empty() {
        let msg = if snap.is_none() {
            "Connecting to daemon…"
        } else {
            "Queue is empty — press Enter in Library to play a song"
        };
        draw_list(f, area, title, vec![msg.to_string()], 0, false);
        return;
    }
    let items: Vec<String> = queue
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{:>3}. {}", i + 1, song_line(s)))
        .collect();
    draw_list(f, area, title, items, app.sel(), true);
}

fn render_playlists(f: &mut Frame, app: &App, area: Rect) {
    let idxs = app.playlist_indices();
    let filter = &app.filters[View::Playlists.index()];
    let mut title = format!("Playlists — {}", idxs.len());
    if app.pl_loading {
        title.push_str(" (loading…)");
    }
    if !filter.is_empty() {
        title.push_str(&format!("  filter: {}", filter));
    }
    if idxs.is_empty() {
        let msg = if app.pl_loading {
            "Loading playlists…"
        } else if filter.is_empty() {
            "No playlists"
        } else {
            "No playlists match the filter"
        };
        draw_list(f, area, title, vec![msg.to_string()], 0, false);
        return;
    }
    let items: Vec<String> = idxs
        .iter()
        .filter_map(|i| app.playlists.get(*i))
        .map(|p| format!("{:<40} {:>3} songs", trunc(&p.name, 40), p.songs.len()))
        .collect();
    draw_list(f, area, title, items, app.sel(), true);
}

fn render_search(f: &mut Frame, app: &App, area: Rect) {
    let title = if app.yt_query.is_empty() {
        "Search + Download — press / and type a query, then Enter".to_string()
    } else {
        format!("Search + Download — \"{}\"", app.yt_query)
    };
    if app.yt_loading {
        draw_list(f, area, title, vec!["Searching yt-dlp…".to_string()], 0, false);
        return;
    }
    if app.yt_results.is_empty() {
        let msg = if app.yt_searched {
            "No results — press / to change the query"
        } else {
            "Press / to enter a query, then Enter"
        };
        draw_list(f, area, title, vec![msg.to_string()], 0, false);
        return;
    }
    let items: Vec<String> = app
        .yt_results
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut flags = String::new();
            if !c.flags.is_empty() {
                flags = format!("  [{}]", c.flags.join(","));
            }
            format!(
                "{:>2}. {:<50} {:<18} {:>6}  score {}{}",
                i + 1,
                trunc(&c.title, 50),
                trunc(&c.uploader, 18),
                mmss(c.duration_secs),
                c.score,
                flags
            )
        })
        .collect();
    draw_list(f, area, title, items, app.sel(), true);
}

fn job_line(job: &DownloadJob) -> String {
    let detail = if let Some(err) = &job.error {
        format!("error: {}", trunc(err, 60))
    } else {
        job.source
            .as_deref()
            .map(|s| trunc(s, 60))
            .unwrap_or_default()
    };
    format!("{:<8} {:<48} {}", job.status, trunc(&job.name, 48), detail)
}

fn render_downloads(f: &mut Frame, app: &App, area: Rect) {
    let dl = app.downloads_snapshot();
    let idxs = app.download_indices(&dl);
    let filter = &app.filters[View::Downloads.index()];
    let mut title = format!("Downloads — {}", idxs.len());
    if !filter.is_empty() {
        title.push_str(&format!("  filter: {}", filter));
    }
    if idxs.is_empty() {
        let msg = if filter.is_empty() {
            "No downloads"
        } else {
            "No downloads match the filter"
        };
        draw_list(f, area, title, vec![msg.to_string()], 0, false);
        return;
    }
    let items: Vec<String> = idxs
        .iter()
        .filter_map(|i| dl.get(*i))
        .map(job_line)
        .collect();
    draw_list(f, area, title, items, app.sel(), true);
}

fn render_history(f: &mut Frame, app: &App, area: Rect) {
    let idxs = app.history_indices();
    let filter = &app.filters[View::History.index()];
    let mut title = format!("History — {} entries", idxs.len());
    if app.hist_loading {
        title.push_str(" (loading…)");
    }
    if !filter.is_empty() {
        title.push_str(&format!("  filter: {}", filter));
    }
    if idxs.is_empty() {
        let msg = if app.hist_loading {
            "Loading history…"
        } else if filter.is_empty() {
            "No history yet"
        } else {
            "No entries match the filter"
        };
        draw_list(f, area, title, vec![msg.to_string()], 0, false);
        return;
    }
    let items: Vec<String> = idxs
        .iter()
        .filter_map(|i| app.history.get(*i))
        .map(|h| {
            format!(
                "{:<55} {:>6}",
                trunc(h.song_name.as_deref().unwrap_or("(unknown)"), 55),
                mmss(h.duration_secs_played as f64)
            )
        })
        .collect();
    draw_list(f, area, title, items, app.sel(), true);
}

fn render_stats(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).split(area);
    let Some(stats) = &app.stats else {
        let msg = if app.stats_loading {
            "Loading stats…"
        } else {
            "Press r to load stats"
        };
        f.render_widget(
            Paragraph::new(Line::from(format!(
                "Stats — {}\nPress r to refresh",
                msg
            ))),
            chunks[0],
        );
        draw_list(
            f,
            chunks[1],
            "Top songs".to_string(),
            vec![msg.to_string()],
            0,
            false,
        );
        return;
    };
    let summary = format!(
        "Total plays: {}    Total time: {}",
        stats.total_plays,
        mmss(stats.total_secs as f64)
    );
    f.render_widget(Paragraph::new(Line::from(summary)), chunks[0]);
    if stats.top_songs.is_empty() {
        draw_list(
            f,
            chunks[1],
            "Top songs".to_string(),
            vec!["No plays yet".to_string()],
            0,
            false,
        );
        return;
    }
    let items: Vec<String> = stats
        .top_songs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            format!(
                "{:>3}. {:<50} {:>5} plays  {:>6}",
                i + 1,
                trunc(t.name.as_deref().unwrap_or("(unknown)"), 50),
                t.plays,
                mmss(t.total_secs as f64)
            )
        })
        .collect();
    draw_list(
        f,
        chunks[1],
        "Top songs — Enter plays".to_string(),
        items,
        app.sel(),
        true,
    );
}

fn render_settings(f: &mut Frame, app: &App, area: Rect) {
    let rows = vec![
        format!("Host: {}", app.host),
        format!("Port: {}", app.port),
    ];
    let title = format!(
        "Settings — endpoint {}  (Enter = edit)",
        app.client.base()
    );
    draw_list(f, area, title, rows, app.sel(), true);
}

fn render_now_playing(f: &mut Frame, app: &App, area: Rect) {
    let snap = app.snapshot.lock().unwrap();
    let line = if let Some(err) = &snap.error {
        Line::from(Span::styled(
            format!("daemon: {}", err),
            Style::new().fg(Color::Red),
        ))
    } else if let Some(np) = &snap.now {
        match &np.current {
            Some(song) => {
                let state = if np.paused {
                    "PAUSED "
                } else if np.playing {
                    "PLAYING"
                } else {
                    "IDLE   "
                };
                let artist = song.artist.as_deref().unwrap_or("");
                let text = format!(
                    "{} {} — {}  {}/{}  vol {:.0}%  repeat {}  mode {}  ({} queued)",
                    state,
                    trunc(&song.name, 40),
                    trunc(artist, 20),
                    mmss(np.elapsed_secs),
                    mmss(np.duration_secs.unwrap_or(0.0)),
                    np.volume * 100.0,
                    np.repeat,
                    np.mode,
                    np.queue_len
                );
                Line::from(Span::styled(
                    text,
                    Style::new().add_modifier(Modifier::BOLD),
                ))
            }
            None => Line::from("Nothing playing — Enter in Library to play a song"),
        }
    } else {
        Line::from("Connecting to daemon…")
    };
    let p = Paragraph::new(line).style(Style::new().add_modifier(Modifier::BOLD));
    f.render_widget(p, area);
}

fn render_footer(f: &mut Frame, app: &App, area: Rect) {
    if let Some(input) = &app.input {
        let prefix = match input.kind {
            InputKind::Filter => format!("/{}", input.text),
            InputKind::YtQuery => format!("Search: {}", input.text),
            InputKind::Host => format!("Host: {}", input.text),
            InputKind::Port => format!("Port: {}", input.text),
        };
        let line = Line::from(vec![
            Span::styled(format!("{}_", prefix), Style::new().fg(Color::Yellow)),
            Span::raw("    Enter: OK   Esc: cancel"),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    if let Some(st) = &app.status {
        let color = match st.kind {
            StatusKind::Error => Color::Red,
            StatusKind::Info => Color::Cyan,
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                st.text.clone(),
                Style::new().fg(color),
            ))),
            area,
        );
        return;
    }
    let mut hints = String::from(
        "Tab: switch  ↑↓: move  Enter: ok  /: search  Space: pause  n: next  +/-: vol  r: reload  q: quit",
    );
    match app.view {
        View::Queue => hints.push_str("  | d: remove  s: shuffle  c: clear"),
        View::Library => hints.push_str("  | a: add to queue"),
        View::Settings => hints.push_str("  | Enter: edit"),
        _ => {}
    }
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            hints,
            Style::new().fg(Color::DarkGray),
        ))),
        area,
    );
}

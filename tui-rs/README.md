# sjnmusic TUI (Rust)

Keyboard-only terminal UI for `sjnmusicd`. Built on
[`ratatui`](https://ratatui.rs/). Talks to the daemon over HTTP at
`127.0.0.1:14567` by default and owns no audio state. Mouse capture is
never enabled.

## Build & Run

```sh
cd tui-rs
cargo run --release
```

## Environment variables

| Variable        | Default     | Meaning     |
| --------------- | ----------- | ----------- |
| `SJNMUSIC_HOST` | `127.0.0.1` | Daemon host |
| `SJNMUSIC_PORT` | `14567`     | Daemon port |

Host and port saved in the Settings view live in
`~/.config/sjnmusic-tui.conf` and take precedence over the environment.

## Keys

| Key            | Action                                          |
| -------------- | ----------------------------------------------- |
| `Tab` / `Shift+Tab` | Next / previous view                       |
| `↑` `↓` or `k` `j`  | Move the selection                         |
| `Enter`        | Confirm (play, open, edit, download, jump)      |
| `/`            | Search / filter (then `Enter` to apply, `Esc` to cancel) |
| `Esc`          | Close search or clear the filter                |
| `Space`        | Pause / resume                                  |
| `n`            | Next song                                       |
| `+` / `-`      | Volume up / down in 2% steps (0–200%)           |
| `r`            | Reload the current view                         |
| `q` / `Ctrl+C` | Quit                                            |
| `d` (Queue)    | Remove selected entry                           |
| `s` (Queue)    | Shuffle the queue                               |
| `c` (Queue)    | Clear the queue                                 |
| `a` (Library)  | Append the selected song to the queue           |

## Views

Library, Queue, Playlists, Search + Download, Downloads, History, Stats,
Settings. Search + Download: `/` enters a query, `Enter` runs the ranked
yt-dlp search, `Enter` on a candidate queues the download.

The UI thread draws and handles keys. A background thread polls
`/now-playing`, `/queue` and `/downloads` every second; view data and
actions run on short-lived worker threads and report back over a channel,
so a stalled daemon never freezes the UI.

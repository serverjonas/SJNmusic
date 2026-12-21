# SJNmusic

SJNmusic is a self-hosted music library and playback system with a local daemon, command-line interface, and graphical user interface.

It is designed to provide a fast and lightweight way to manage a personal music collection, create playlists, and control playback from multiple clients.

## Features

* Local music library
* Fast fuzzy search
* Playlist management
* Playback queue
* HTTP daemon (`sjnmusicd`)
* Command-line client (`sjnmusic`)
* Graphical user interface
* Asynchronous downloads
* Upload of local files from a remote client, with progress
* Local metadata database
* Shuffle and repeat modes
* Adaptive Smart playback mode (personalized rolling queue)
* Playback history and statistics
* JSON output for scripting and automation

## Components

| Component   | Description                                                      |
| ----------- | ---------------------------------------------------------------- |
| `sjnmusicd` | Background daemon responsible for the music library and playback |
| `sjnmusic`  | Command-line client communicating with the daemon                |
| GUI         | Graphical interface for everyday use                             |

## Installation

Currently there are no official packages.

Clone the repository and build using Cargo:

```bash
git clone <repository-url>
cd SJNmusic
cargo build --release
```

## Basic Usage

Start the daemon:

```bash
target/release/sjnmusicd
```

Show all songs:

```bash
cli/sjnmusic songs
```

Play a song:

```bash
cli/sjnmusic play "song from my libary"
```

Create a playlist:

```bash
cli/sjnmusic pl-new "favourites"
```

Show playback status:

```bash
cli/sjnmusic status
```

Start adaptive Smart playback (learns from what you finish and skip, keeps a
rolling queue of 5 upcoming tracks):

```bash
cli/sjnmusic smart            # activate and print current + upcoming queue
cli/sjnmusic smart --watch    # keep the display refreshed live
cli/sjnmusic smart-status     # show Smart status without changing mode
cli/sjnmusic smart-stop       # leave Smart mode (keeps current queue)
cli/sjnmusic smart-scores     # all songs with their evaluated Smart score (most liked first)
```

`smart` is also available as a button in the GUI now-playing footer and in
the Queue view. Switching to normal playback (`play`, `play-all`, `shuffle`,
`clear`, playlist play, or queue edits) stops Smart mode automatically.

Smart tuning lives in the `[smart]` section of `~/.sjn/music/config.toml`:

```toml
[smart]
queue_size = 5
recent_window = 20
session_weight = 8.0
complete_bonus = 1.0
skip_penalty = 1.0
skip_curve = 1.5
repeat_bonus = 0.15
recency_bonus = 0.3
recency_days = 14.0
new_track_bonus = 0.4
history_half_life_days = 30.0
exploration = 0.25
temperature = 2.0
```

`session_weight` controls how strongly the current session outweighs older
listening history. `skip_curve` controls how quickly the penalty for skipping
shrinks near the end of a track. `recent_window` is the number of recently
played tracks Smart prefers to avoid.

Add local audio files to the library. Files on this machine are uploaded
to the daemon, so this also works when the daemon runs on another host:

```bash
cli/sjnmusic import "song.mp3" "other.flac"
```

A path that only exists on the daemon host is still sent as a path. The
upload prints its progress in percent, and the daemon stores the tags
(title, artist, album) that are already inside the file.

The GUI does the same: **Search + Download → Browse…** lets you pick one or
more files and shows a progress bar while they upload.

## Download Support

SJNmusic can optionally use external tools such as `yt-dlp` to import media into the local music library.

Downloaded media becomes part of the user's local library and can then be searched, organized, and played like any other local file.

SJNmusic itself does **not** provide, host, distribute, or include any copyrighted media.

## Legal Notice

Users are solely responsible for ensuring that any media they access or download complies with applicable copyright laws and the terms of service of the platforms they use.

SJNmusic is a general-purpose music management application. It is intended for managing media that the user is legally permitted to access and store.

## Project Status

SJNmusic is currently under active development.

Interfaces, commands, APIs, and file formats may change between releases.

Bug reports, feature requests, and pull requests are welcome.

## License

This project is licensed under the MIT License.

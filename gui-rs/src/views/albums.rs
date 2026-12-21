//! Albums view: library grouped by album + artist. Shows the embedded
//! cover art (or a sidecar cover.jpg/folder.jpg) via `/songs/{id}/cover`.
//! Clicking an album opens its track list.

use std::sync::Arc;

use eframe::egui;

use crate::app::SJNMusicApp;
use crate::daemon::{Album, DaemonClient};
use crate::state::ToastLevel;

fn album_key(a: &Album) -> String {
    format!("{}\u{1f}{}", a.artist, a.name)
}

pub fn show(ui: &mut egui::Ui, app: &mut SJNMusicApp) {
    if !app.albums_loaded {
        app.albums_loaded = true;
        match app.daemon.albums() {
            Ok(list) => app.albums_data = list,
            Err(e) => app.push_toast(
                format!("Albums unavailable: {e}"),
                ToastLevel::Warn,
            ),
        }
    }

    if let Some(key) = app.selected_album.clone() {
        if let Some(album) = app.albums_data.iter().find(|a| album_key(a) == key).cloned() {
            album_detail(ui, app, &album);
            return;
        } else {
            app.selected_album = None;
        }
    }

    ui.horizontal(|ui| {
        ui.heading("Albums");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Refresh").clicked() {
                match app.daemon.albums() {
                    Ok(list) => app.albums_data = list,
                    Err(e) => app.push_toast(
                        format!("Albums refresh failed: {e}"),
                        ToastLevel::Warn,
                    ),
                }
            }
            ui.label(
                egui::RichText::new(format!("{} albums", app.albums_data.len()))
                    .small()
                    .weak(),
            );
        });
    });
    ui.separator();

    if app.albums_data.is_empty() {
        ui.label(egui::RichText::new("No albums yet — the library is empty.").weak());
        return;
    }

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let albums = app.albums_data.clone();
            ui.horizontal_wrapped(|ui| {
                for album in &albums {
                    album_card(ui, app, album);
                }
            });
        });
}

fn album_card(ui: &mut egui::Ui, app: &mut SJNMusicApp, album: &Album) {
    let key = album_key(album);
    egui::Frame::group(ui.style())
        .fill(ui.visuals().faint_bg_color)
        .show(ui, |ui| {
            ui.set_width(180.0);
            ui.vertical(|ui| {
                let resp = app.cover_image(ui, album.cover_song_id, 150.0);
                if resp.clicked() {
                    app.selected_album = Some(key.clone());
                }
                ui.add_space(4.0);
                if ui
                    .add(egui::Label::new(egui::RichText::new(&album.name).strong()).sense(egui::Sense::click()))
                    .clicked()
                {
                    app.selected_album = Some(key.clone());
                }
                ui.label(egui::RichText::new(&album.artist).small().weak());
                let mut meta = format!("{} songs", album.song_count);
                if let Some(y) = album.year {
                    meta = format!("{y} · {meta}");
                }
                ui.label(egui::RichText::new(meta).small().weak());
            });
        });
}

fn album_detail(ui: &mut egui::Ui, app: &mut SJNMusicApp, album: &Album) {
    ui.horizontal(|ui| {
        if ui.button("⬅ Back to albums").clicked() {
            app.selected_album = None;
        }
        ui.heading(&album.name);
    });
    ui.separator();

    ui.horizontal(|ui| {
        app.cover_image(ui, album.cover_song_id, 140.0);
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(&album.artist).strong().size(16.0));
            let mut meta = format!("{} songs", album.song_count);
            if let Some(y) = album.year {
                meta = format!("{y} · {meta}");
            }
            ui.label(egui::RichText::new(meta).weak());
            ui.add_space(8.0);
            if ui.button("▶ Play all").clicked() {
                play_album(app, &album.songs);
            }
        });
    });
    ui.add_space(8.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (idx, song) in album.songs.iter().enumerate() {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().faint_bg_color)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let track = song
                                .track_number
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| (idx + 1).to_string());
                            ui.label(format!("{track}."));
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(&song.name).strong());
                                let mut meta = format!("id {}", song.id);
                                if let Some(d) = song.duration_secs {
                                    meta.push_str(&format!(" · {}", crate::fmt::mmss(d)));
                                }
                                ui.label(egui::RichText::new(meta).small().weak());
                            });
                            if let Some(new_rating) = crate::fmt::stars_widget(ui, song.rating) {
                                crate::views::library::apply_rating(app, song.id, new_rating);
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("+queue").clicked() {
                                        app.fire_action(
                                            "/add",
                                            serde_json::json!({"query": song.name}),
                                        );
                                    }
                                    if ui.button("▶ play").clicked() {
                                        app.fire_action(
                                            "/play",
                                            serde_json::json!({"query": song.name}),
                                        );
                                    }
                                },
                            );
                        });
                    });
            }
        });
}

/// Replace the queue with this album's tracks in order. The first track is
/// sent with `/play`, the rest are appended with `/add` on a worker thread.
fn play_album(app: &mut SJNMusicApp, songs: &[crate::daemon::Song]) {
    if songs.is_empty() {
        return;
    }
    let names: Vec<String> = songs.iter().map(|s| s.name.clone()).collect();
    let daemon: Arc<DaemonClient> = app.daemon.clone();
    std::thread::spawn(move || {
        if let Some(first) = names.first() {
            if let Err(e) = daemon.play(first) {
                log::warn!("album play failed: {e}");
                return;
            }
        }
        for name in names.iter().skip(1) {
            if let Err(e) = daemon.add(name) {
                log::warn!("album add failed: {e}");
            }
        }
    });
    app.push_toast(
        format!("Playing {} tracks", songs.len()),
        ToastLevel::Success,
    );
}

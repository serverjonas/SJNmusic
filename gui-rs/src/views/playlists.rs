//! Playlists list view: regular playlists (create/open/delete) plus
//! rule-based smart playlists with a compact creation form. The smart
//! playlist song lists live in the dedicated `smart_playlist` view.

use std::sync::Arc;

use eframe::egui;

use crate::app::SJNMusicApp;
use crate::daemon::{DaemonClient, Playlist, SmartPlaylist};
use crate::state::Route;

pub fn show(ui: &mut egui::Ui, app: &mut SJNMusicApp) {
    ui.heading("Playlists");
    ui.separator();

    ui.horizontal(|ui| {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut app.new_playlist_name)
                .hint_text("new playlist name")
                .desired_width(f32::INFINITY),
        );
        let can_create = !app.new_playlist_name.trim().is_empty();
        let enter_create = resp.lost_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Enter))
            && can_create;
        if ui.add_enabled(can_create, egui::Button::new("Create")).clicked()
            || enter_create
        {
            let name = app.new_playlist_name.trim().to_string();
            app.push_toast(
                format!("Creating \"{}\"…", name),
                crate::state::ToastLevel::Info,
            );
            // Try synchronously so we only clear the input on success —
            // on duplicate-name failure we keep the user's text and show
            // an error toast, instead of navigating to a phantom route.
            let daemon: Arc<DaemonClient> = app.daemon.clone();
            match daemon.create_playlist(&name) {
                Ok(_) => {
                    app.new_playlist_name.clear();
                    // Refresh the list so the new row appears immediately.
                    match daemon.playlists() {
                        Ok(list) => app.playlists_data = list,
                        Err(e) => app.push_toast(
                            format!("Refresh failed: {}", e),
                            crate::state::ToastLevel::Warn,
                        ),
                    }
                }
                Err(e) => {
                    app.push_toast(
                        format!("Create failed: {}", e),
                        crate::state::ToastLevel::Error,
                    );
                    // Input retained so the user can fix and retry.
                }
            }
        }

        if ui.button("Refresh").clicked() {
            match app.daemon.playlists() {
                Ok(list) => app.playlists_data = list,
                Err(e) => app.push_toast(
                    format!("Refresh failed: {}", e),
                    crate::state::ToastLevel::Warn,
                ),
            }
        }
    });

    // First-paint hydration: fetch synchronously so the list isn't empty
    // when the user lands on this view. Only on the very first render.
    if app.playlists_data.is_empty() && app.playlists_data.is_empty() {
        if let Ok(list) = app.daemon.playlists() {
            app.playlists_data = list;
        }
    }
    if !app.smart_playlists_loaded {
        app.smart_playlists_loaded = true;
        match app.daemon.smart_playlists() {
            Ok(list) => app.smart_playlists_data = list,
            Err(e) => log::warn!("smart playlists fetch failed: {e}"),
        }
    }

    ui.add_space(8.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if app.playlists_data.is_empty() {
                ui.label(egui::RichText::new("No playlists yet.").weak());
            } else {
                for pl in app.playlists_data.clone() {
                    row(ui, &pl, app);
                }
            }

            ui.add_space(12.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("✦ Smart Playlists").strong().size(16.0));
                ui.label(
                    egui::RichText::new("rule-based, update automatically")
                        .small()
                        .weak(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        match app.daemon.smart_playlists() {
                            Ok(list) => app.smart_playlists_data = list,
                            Err(e) => app.push_toast(
                                format!("Refresh failed: {e}"),
                                crate::state::ToastLevel::Warn,
                            ),
                        }
                    }
                });
            });
            ui.add_space(4.0);

            smart_create_form(ui, app);
            ui.add_space(8.0);

            if app.smart_playlists_data.is_empty() {
                ui.label(egui::RichText::new("No smart playlists yet.").weak());
            } else {
                for spl in app.smart_playlists_data.clone() {
                    smart_row(ui, &spl, app);
                }
            }
        });
}

fn row(ui: &mut egui::Ui, pl: &Playlist, app: &mut SJNMusicApp) {
    egui::Frame::group(ui.style())
        .fill(ui.visuals().faint_bg_color)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("▶");
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&pl.name).strong());
                    ui.label(
                        egui::RichText::new(format!("{} songs", pl.songs.len()))
                            .small()
                            .weak(),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("delete").clicked() {
                        let name = pl.name.clone();
                        let daemon: Arc<DaemonClient> = app.daemon.clone();
                        std::thread::spawn(move || {
                            if let Err(e) = daemon.delete_playlist(&name) {
                                log::warn!("delete playlist failed: {e}");
                            }
                        });
                        app.playlists_data.retain(|p| p.name != pl.name);
                        app.push_toast(
                            format!("Deleted \"{}\"", pl.name),
                            crate::state::ToastLevel::Info,
                        );
                    }
                    if ui.button("open").clicked() {
                        app.route = Route::Playlist(pl.name.clone());
                    }
                });
            });
        });
}

fn smart_create_form(ui: &mut egui::Ui, app: &mut SJNMusicApp) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(egui::RichText::new("New smart playlist").strong());
        let mut form = app.new_smart_form.clone();
        crate::views::smart_playlist::rules_form(ui, &mut form);
        ui.add_space(4.0);
        let can_create = !form.name.trim().is_empty();
        if ui
            .add_enabled(can_create, egui::Button::new("Create smart playlist"))
            .clicked()
        {
            let name = form.name.trim().to_string();
            let daemon: Arc<DaemonClient> = app.daemon.clone();
            match daemon.save_smart_playlist(&name, &form.to_rules()) {
                Ok(pl) => {
                    app.smart_playlists_data.retain(|p| p.name != pl.name);
                    app.smart_playlists_data.push(pl.clone());
                    app.push_toast(
                        format!("Saved \"{}\" ({} songs)", pl.name, pl.song_count),
                        crate::state::ToastLevel::Success,
                    );
                    app.new_smart_form = crate::app::SmartForm::default();
                    return;
                }
                Err(e) => app.push_toast(
                    format!("Create failed: {e}"),
                    crate::state::ToastLevel::Error,
                ),
            }
        }
        app.new_smart_form = form;
    });
}

fn smart_row(ui: &mut egui::Ui, spl: &SmartPlaylist, app: &mut SJNMusicApp) {
    egui::Frame::group(ui.style())
        .fill(ui.visuals().faint_bg_color)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("✦");
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&spl.name).strong());
                    ui.label(
                        egui::RichText::new(format!(
                            "{} matching songs · {}",
                            spl.song_count,
                            rule_summary(spl)
                        ))
                        .small()
                        .weak(),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("delete").clicked() {
                        let name = spl.name.clone();
                        let daemon: Arc<DaemonClient> = app.daemon.clone();
                        if let Err(e) = daemon.delete_smart_playlist(&name) {
                            app.push_toast(
                                format!("Delete failed: {e}"),
                                crate::state::ToastLevel::Error,
                            );
                            return;
                        }
                        app.smart_playlists_data.retain(|p| p.name != spl.name);
                        app.smart_playlist_data.remove(&spl.name);
                        app.push_toast(
                            format!("Deleted \"{}\"", spl.name),
                            crate::state::ToastLevel::Info,
                        );
                    }
                    if ui.button("▶ play").clicked() {
                        let name = spl.name.clone();
                        let daemon: Arc<DaemonClient> = app.daemon.clone();
                        match daemon.play_smart_playlist(&name) {
                            Ok(_) => {
                                app.route = Route::Queue;
                                app.push_toast(
                                    format!(
                                        "Playing \"{}\" ({} songs)",
                                        spl.name, spl.song_count
                                    ),
                                    crate::state::ToastLevel::Success,
                                );
                            }
                            Err(e) => app.push_toast(
                                format!("Play failed: {e}"),
                                crate::state::ToastLevel::Error,
                            ),
                        }
                    }
                    if ui.button("open").clicked() {
                        app.route = Route::SmartPlaylist(spl.name.clone());
                    }
                });
            });
        });
}

fn rule_summary(spl: &SmartPlaylist) -> String {
    let r = &spl.rules;
    let mut parts: Vec<String> = Vec::new();
    if let Some(g) = &r.genre {
        parts.push(format!("genre={g}"));
    }
    if let Some(a) = &r.artist {
        parts.push(format!("artist={a}"));
    }
    if let Some(al) = &r.album {
        parts.push(format!("album={al}"));
    }
    if let Some(n) = r.min_rating {
        parts.push(format!("≥{n}★"));
    }
    if let Some(d) = r.played_within_days {
        parts.push(format!("played≤{d}d"));
    }
    if let Some(d) = r.not_played_days {
        parts.push(format!("not played {d}d"));
    }
    if let Some(n) = r.min_plays {
        parts.push(format!("plays≥{n}"));
    }
    if let Some(l) = r.limit {
        parts.push(format!("limit {l}"));
    }
    if let Some(s) = &r.sort {
        parts.push(format!("sort={s}"));
    }
    if parts.is_empty() {
        "all songs".to_string()
    } else {
        parts.join(" · ")
    }
}

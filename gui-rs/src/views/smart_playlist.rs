//! Single smart-playlist view: evaluated songs plus an editable rule form.
//! Rules are stored on the daemon; the song list is recomputed there every
//! time the playlist is fetched.

use std::sync::Arc;

use eframe::egui;

use crate::app::{SJNMusicApp, SmartForm};
use crate::daemon::DaemonClient;
use crate::state::{Route, ToastLevel};

/// Reusable smart-playlist rule editor. Shared by the create form in the
/// Playlists view and the edit form here.
pub fn rules_form(ui: &mut egui::Ui, form: &mut SmartForm) {
    egui::Grid::new("smart-rules-grid")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            ui.label("Name:");
            ui.text_edit_singleline(&mut form.name);
            ui.end_row();

            ui.label("Genre contains:");
            ui.text_edit_singleline(&mut form.genre);
            ui.end_row();

            ui.label("Artist contains:");
            ui.text_edit_singleline(&mut form.artist);
            ui.end_row();

            ui.label("Album contains:");
            ui.text_edit_singleline(&mut form.album);
            ui.end_row();

            ui.label("Minimum rating:");
            ui.horizontal(|ui| {
                ui.add(egui::Slider::new(&mut form.min_rating, 0..=5).text("stars (0=any)"));
                if ui.button("♥ Favorites").clicked() {
                    form.min_rating = 4;
                }
            });
            ui.end_row();

            ui.label("Min / max year:");
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut form.min_year)
                        .range(0..=2100)
                        .speed(1.0),
                );
                ui.label("to");
                ui.add(
                    egui::DragValue::new(&mut form.max_year)
                        .range(0..=2100)
                        .speed(1.0),
                );
                ui.label("(0=any)");
            });
            ui.end_row();

            ui.label("Played within days:");
            ui.add(
                egui::DragValue::new(&mut form.played_within_days)
                    .range(0..=3650)
                    .speed(1.0),
            );
            ui.end_row();

            ui.label("Not played for days:");
            ui.add(
                egui::DragValue::new(&mut form.not_played_days)
                    .range(0..=3650)
                    .speed(1.0),
            );
            ui.end_row();

            ui.label("Min plays / max plays:");
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut form.min_plays)
                        .range(0..=10000)
                        .speed(1.0),
                );
                ui.label("to");
                ui.add(
                    egui::DragValue::new(&mut form.max_plays)
                        .range(0..=10000)
                        .speed(1.0),
                );
                ui.label("(0=any)");
            });
            ui.end_row();

            ui.label("Max songs:");
            ui.add(
                egui::DragValue::new(&mut form.limit)
                    .range(0..=5000)
                    .speed(1.0),
            );
            ui.end_row();

            ui.label("Sort by:");
            egui::ComboBox::from_id_salt("smart-sort")
                .selected_text(form.sort.clone())
                .show_ui(ui, |ui| {
                    for opt in ["name", "rating", "plays", "last_played", "year", "random"] {
                        ui.selectable_value(&mut form.sort, opt.to_string(), opt);
                    }
                });
            ui.end_row();
        });
    ui.label(
        egui::RichText::new(
            "All filled filters must match. 0 / empty fields are ignored.",
        )
        .small()
        .weak(),
    );
}

pub fn show(ui: &mut egui::Ui, app: &mut SJNMusicApp, name: &str) {
    if !app.smart_playlist_data.contains_key(name) {
        match app.daemon.get_smart_playlist(name) {
            Ok(pl) => {
                app.smart_edit_form = SmartForm::from_playlist(&pl);
                app.smart_edit_for = Some(name.to_string());
                app.smart_playlist_data.insert(name.to_string(), pl);
            }
            Err(e) => {
                app.push_toast(
                    format!("Open \"{}\" failed: {}", name, e),
                    ToastLevel::Warn,
                );
                app.route = Route::Playlists;
                return;
            }
        }
    }
    let pl = match app.smart_playlist_data.get(name).cloned() {
        Some(p) => p,
        None => return,
    };

    ui.horizontal(|ui| {
        if ui.button("⬅ Back").clicked() {
            app.route = Route::Playlists;
        }
        ui.heading(format!("✦ {}", pl.name));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("🗑 Delete").clicked() {
                let spl_name = name.to_string();
                let daemon: Arc<DaemonClient> = app.daemon.clone();
                if let Err(e) = daemon.delete_smart_playlist(&spl_name) {
                    app.push_toast(format!("Delete failed: {e}"), ToastLevel::Error);
                    return;
                }
                app.smart_playlist_data.remove(&spl_name);
                app.smart_playlists_data.retain(|p| p.name != spl_name);
                app.smart_playlists_loaded = false;
                app.route = Route::Playlists;
                app.push_toast(format!("Deleted \"{}\"", pl.name), ToastLevel::Info);
            }
            if ui.button("▶ Play all").clicked() {
                let spl_name = name.to_string();
                let daemon: Arc<DaemonClient> = app.daemon.clone();
                match daemon.play_smart_playlist(&spl_name) {
                    Ok(_) => {
                        app.route = Route::Queue;
                        app.push_toast(
                            format!("Playing \"{}\" ({} songs)", pl.name, pl.song_count),
                            ToastLevel::Success,
                        );
                    }
                    Err(e) => app.push_toast(format!("Play failed: {e}"), ToastLevel::Error),
                }
            }
        });
    });
    ui.separator();

    ui.label(
        egui::RichText::new(format!("{} matching songs", pl.song_count))
            .small()
            .weak(),
    );

    egui::CollapsingHeader::new("Edit rules")
        .default_open(false)
        .show(ui, |ui| {
            let mut form = app.smart_edit_form.clone();
            rules_form(ui, &mut form);
            ui.add_space(4.0);
            if ui.button("💾 Save changes").clicked() {
                let new_name = form.name.trim().to_string();
                if new_name.is_empty() {
                    app.push_toast("Name must not be empty", ToastLevel::Warn);
                } else {
                    let old_name = name.to_string();
                    let daemon: Arc<DaemonClient> = app.daemon.clone();
                    match daemon.update_smart_playlist(
                        &old_name,
                        Some(&new_name),
                        Some(&form.to_rules()),
                    ) {
                        Ok(updated) => {
                            app.smart_playlist_data.remove(&old_name);
                            app.smart_edit_form = SmartForm::from_playlist(&updated);
                            app.smart_edit_for = Some(updated.name.clone());
                            app.smart_playlist_data
                                .insert(updated.name.clone(), updated.clone());
                            app.smart_playlists_data.retain(|p| p.name != old_name);
                            app.smart_playlists_data.push(updated.clone());
                            app.route = Route::SmartPlaylist(updated.name.clone());
                            app.push_toast(
                                format!("Saved \"{}\" ({} songs)", updated.name, updated.song_count),
                                ToastLevel::Success,
                            );
                        }
                        Err(e) => {
                            app.push_toast(format!("Save failed: {e}"), ToastLevel::Error);
                        }
                    }
                }
            }
            app.smart_edit_form = form;
        });

    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if pl.songs.is_empty() {
                ui.label(
                    egui::RichText::new("No songs match these rules yet.").weak(),
                );
                return;
            }
            for (idx, song) in pl.songs.iter().enumerate() {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().faint_bg_color)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(format!("{}.", idx + 1));
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(&song.name).strong());
                                let mut meta = format!("id {}", song.id);
                                if let Some(artist) = song.artist.as_deref() {
                                    meta.push_str(&format!(" · {artist}"));
                                }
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

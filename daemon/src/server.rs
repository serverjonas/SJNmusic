use std::sync::{Arc, Mutex};

use log::{debug, error, info, warn};
use serde::Serialize;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::audio::AudioCmd;
use crate::auth;
use crate::config::MetadataConfig;
use crate::metadata;
use crate::scan;
use crate::state::{
    init_async, init_batch, retry_download, DaemonState, RepeatMode, SmartPlaylistRules,
};
use crate::youtube::{pick_best, rank_query, AUTO_PICK_MARGIN};

#[derive(Serialize)]
struct ApiError {
    error: String,
}

fn json_response<T: Serialize>(status: u16, body: &T) -> Response<std::io::Cursor<Vec<u8>>> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|e| {
        error!("JSON serialization failed: {e}");
        br#"{"error":"serialization failed"}"#.to_vec()
    });
    Response::from_data(bytes)
        .with_status_code(StatusCode(status))
        .with_header(
            Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
        )
}

fn error_response(msg: impl Into<String>) -> Response<std::io::Cursor<Vec<u8>>> {
    json_response(400, &ApiError { error: msg.into() })
}

fn binary_response(
    status: u16,
    content_type: &str,
    bytes: Vec<u8>,
) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_data(bytes)
        .with_status_code(StatusCode(status))
        .with_header(
            Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()).unwrap(),
        )
}

fn parse_body(body: &str) -> serde_json::Result<serde_json::Value> {
    if body.trim().is_empty() {
        Ok(serde_json::Value::Null)
    } else {
        serde_json::from_str(body)
    }
}

pub fn start_server(
    state: Arc<Mutex<DaemonState>>,
    host: &str,
    port: u16,
    auth_token: Option<String>,
) {
    let addr = format!("{host}:{port}");
    let server = match Server::http(&addr) {
        Ok(s) => {
            info!("HTTP server listening on http://{addr}");
            info!("Set RUST_LOG=debug for verbose logs");
            if auth_token.is_some() {
                info!(
                    "Bearer-token authentication enabled (remote peers require Authorization: Bearer <token>)"
                );
            } else {
                info!("Authentication disabled (all peers trusted)");
            }
            s
        }
        Err(e) => {
            error!("Failed to bind HTTP server on {addr}: {e}");
            return;
        }
    };

    for request in server.incoming_requests() {
        let state = state.clone();
        let url = request.url().to_string();
        let method = request.method().clone();
        // Clone per request so handlers can borrow it; tiny_http consumes
        // `request` in `respond`, so we can't share a long-lived binding
        // across the loop without sending it back in.
        let auth_token = auth_token.clone();
        if let Err(e) = handle(request, state, &method, &url, &auth_token) {
            warn!("Failed to respond: {e}");
        }
    }
}

fn read_body(request: &mut Request) -> Result<String, std::io::Error> {
    let mut s = String::new();
    let _ = request.as_reader().read_to_string(&mut s)?;
    Ok(s)
}

/// `POST /import/upload?name=FILE`: the body is the file itself.
///
/// The bytes stream straight into a temp file in the songs dir, capped at
/// the same 500 MiB limit the URL download path uses, so a runaway client
/// cannot fill the SD card. Only then is the file validated and registered
/// (with its embedded tags). The upload runs on the request thread, so a
/// big upload blocks other HTTP calls until it finishes; playback is
/// unaffected because it runs on its own audio thread.
fn handle_import_upload(
    mut request: Request,
    state: Arc<Mutex<DaemonState>>,
    url: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let params = parse_query(url);
    let name = params
        .get("name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let name = match name {
        Some(n) => n,
        None => {
            let resp = error_response("missing 'name' query parameter");
            return Ok(request.respond(resp)?);
        }
    };
    let ext = std::path::Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !crate::remote::AUDIO_EXTS.contains(&ext.as_str()) {
        let resp = error_response(format!(
            "unsupported audio format '.{ext}' (supported: {})",
            crate::remote::AUDIO_EXTS.join(", ")
        ));
        return Ok(request.respond(resp)?);
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = crate::paths::songs_dir().join(format!(".upload-{stamp}.{ext}"));
    if let Some(parent) = temp.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            let resp = error_response(format!("create library dir: {e}"));
            return Ok(request.respond(resp)?);
        }
    }

    let limit = crate::remote::MAX_AUDIO_BYTES;
    let received = (|| -> Result<u64, String> {
        let mut file =
            std::fs::File::create(&temp).map_err(|e| format!("create temp file: {e}"))?;
        // Bind the reader first: `take` needs a sized receiver, and
        // `as_reader()` returns `&mut dyn Read`.
        let reader: &mut dyn std::io::Read = request.as_reader();
        let mut limited = std::io::Read::take(reader, limit + 1);
        let bytes = std::io::copy(&mut limited, &mut file).map_err(|e| format!("read upload: {e}"))?;
        file.sync_all().map_err(|e| format!("flush upload: {e}"))?;
        Ok(bytes)
    })();

    let bytes = match received {
        Ok(b) if b == 0 => {
            let _ = std::fs::remove_file(&temp);
            let resp = error_response("upload was empty");
            return Ok(request.respond(resp)?);
        }
        Ok(b) if b > limit => {
            let _ = std::fs::remove_file(&temp);
            let resp = json_response(
                413,
                &ApiError {
                    error: format!("upload exceeds the {} MiB limit", limit / (1024 * 1024)),
                },
            );
            return Ok(request.respond(resp)?);
        }
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            warn!("Upload failed: {e}");
            let resp = error_response(e);
            return Ok(request.respond(resp)?);
        }
    };

    let imported = {
        let mut st = match state.lock() {
            Ok(s) => s,
            Err(p) => {
                error!("State mutex poisoned: {p}");
                let _ = std::fs::remove_file(&temp);
                let resp = error_response("internal state error");
                return Ok(request.respond(resp)?);
            }
        };
        st.import_uploaded(&temp, &name)
    };
    // `import_uploaded` consumes the temp file on success; anything left
    // (duplicate, invalid audio, copy error) is cleaned up here.
    if temp.exists() {
        let _ = std::fs::remove_file(&temp);
    }

    match imported {
        Ok(song) => {
            info!("Accepted upload {name} ({bytes} bytes) as song {}", song.id);
            let id = song.id;
            let resp = json_response(
                200,
                &serde_json::json!({ "imported": [song], "failed": [] }),
            );
            metadata::maybe_recognize_async(id);
            Ok(request.respond(resp)?)
        }
        Err(e) => {
            warn!("Upload {name} rejected: {e}");
            let resp = error_response(e);
            Ok(request.respond(resp)?)
        }
    }
}

fn handle(
    mut request: Request,
    state: Arc<Mutex<DaemonState>>,
    method: &Method,
    url: &str,
    auth_token: &Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = url.split('?').next().unwrap_or(url);
    let route = route_for(method, path);

    // ----------------------------------------------------------------
    // Token / pairing endpoints bypass the bearer check but enforce a
    // hard localhost requirement: they only respond to loopback peers.
    // A non-local request to /auth/token or /auth/pair is a misuse, and
    // returning a clear 403 (rather than 401, which would imply "you
    // could supply the right credential") avoids confusing attackers
    // who probe them from off-host.
    // ----------------------------------------------------------------
    match route {
        Route::AuthTokenGet => return handle_auth_token(request, auth_token),
        Route::AuthPair => return handle_auth_pair(request, auth_token),
        _ => {}
    }

    if matches!(route, Route::Help) {
        let resp = json_response(200, &serde_json::json!({
            "endpoints": [
                "GET  /help",
                "GET  /auth/token (localhost-only; returns the bearer token when auth is enabled)",
                "POST /auth/pair (localhost-only; pairing-style token endpoint, currently returns the same token as /auth/token)",
                "GET  /songs?q=&min_rating=&sort= (sort: name|rating|artist|album|year|duration)",
                "GET  /songs/{id} (full metadata + original source)",
                "GET  /songs/{id}/cover (embedded cover art or cover.jpg/folder.jpg; image bytes)",
                "GET  /albums (library grouped into albums with songs)",
                "POST /songs/{id}/rating {rating: 0..5} (0 clears the rating)",
                "POST /rate {song_id|query, rating: 0..5}",
                "GET  /search?q=... (best match) or POST /search {query}",
                "GET  /search/all?q=... (every match above threshold)",
                "GET  /search/yt?q=...&limit=N (raw yt-dlp candidates for picker)",
                "GET  /search/yt/ranked?q=...&limit=N (scored + sorted candidates; re-ranks 3 query variants)",
                "GET  /pick?q=...&limit=N&margin=N (auto-pick when top score > runner-up by margin, otherwise returns candidates)",
                "GET  /queue",
                "GET  /now-playing",
                "GET  /downloads",
                "POST /downloads/retry {id} (re-queue a failed download job)",
                "GET  /history?limit=N",
                "GET  /stats",
                "GET  /repeat",
                "GET  /volume",
                "POST /play {query}",
                "POST /add {query}",
                "POST /del {query}",
                "POST /init {song} or {name?, url} (async; url may be an audio-file URL)",
                "POST /init/batch {songs:[...]}",
                "POST /import {path} or {paths:[...]} (add local audio files to the library)",
                "POST /import/upload?name=FILE (raw audio bytes in the body; adds the uploaded file to the library)",
                "GET  /metadata/status",
                "GET  /metadata/settings",
                "POST /metadata/settings (update the [metadata] config section)",
                "POST /metadata/test {service: acoustid|musicbrainz}",
                "POST /metadata/scan {force} (start a library scan)",
                "GET  /metadata/scan (progress / result)",
                "POST /metadata/scan/cancel",
                "POST /metadata/recognize {song_id|query, force}",
                "POST /metadata/sync {song_id|query} (DB -> file tags)",
                "POST /play/all",
                "GET  /smart (Smart mode status, current track, upcoming queue)",
                "GET  /smart/scores (all songs with their evaluated Smart preference score)",
                "POST /smart (activate adaptive Smart playback)",
                "POST /smart/stop (deactivate Smart playback)",
                "POST /skip",
                "POST /queue/shuffle",
                "POST /queue/clear",
                "POST /queue/remove {pos} (1-based position in /queue output)",
                "POST /queue/jump {pos} (start this entry now, drop the ones before it)",
                "POST /queue/reorder {from, to} (1-based)",
                "GET  /playlists",
                "POST /playlists {name}",
                "GET  /playlists/{name}",
                "PATCH /playlists/{name} {name}",
                "DELETE /playlists/{name}",
                "POST /playlists/{name}/add {query}",
                "POST /playlists/{name}/play",
                "DELETE /playlists/{name}/songs/{id}",
                "POST /playlists/{name}/reorder {from, to}",
                "POST /playlists/{name}/duplicate {name}",
                "GET  /smart-playlists (rule-based playlists with matching songs)",
                "POST /smart-playlists {name, rules} (create or replace rules)",
                "GET  /smart-playlists/{name}",
                "PATCH /smart-playlists/{name} {name?, rules?}",
                "DELETE /smart-playlists/{name}",
                "POST /smart-playlists/{name}/play",
            ]
        }));
        return Ok(request.respond(resp)?);
    }

    // ----------------------------------------------------------------
    // Auth gate for every other route. We deliberately do NOT log the
    // Authorization header's value (or even its presence with explicit
    // token bytes) — the attacker-supplied bytes are the secret. Only
    // the route + method is logged so an operator can correlate
    // rejections with client intent.
    // ----------------------------------------------------------------
    if !auth::request_is_authorized(&request, auth_token.as_deref()) {
        debug!(
            "auth: rejecting {method} {path} from {} (no/invalid token)",
            request
                .remote_addr()
                .map(|a| a.ip().to_string())
                .unwrap_or_else(|| "<unknown>".to_string())
        );
        let mut resp = json_response(
            401,
            &ApiError {
                error: "unauthorized".to_string(),
            },
        );
        // Advertise the auth scheme to well-behaved clients (the CLI's
        // auto-fetch fallback, future GUI implementations, third-party
        // tools). The `realm` is purely informational; the daemon
        // doesn't currently namespace per-user, so a single realm label
        // is sufficient. We only attach the header when authentication
        // IS actually enabled, so a 401 from a daemon with auth off
        // doesn't advertise a mechanism that wouldn't accept a token.
        if auth_token.is_some() {
            if let Ok(h) = Header::from_bytes(
                &b"WWW-Authenticate"[..],
                &b"Bearer realm=\"sjnmusicd\""[..],
            ) {
                resp.add_header(h);
            }
        }
        return Ok(request.respond(resp)?);
    }

    // `/import/upload` carries raw audio bytes, not JSON, so it is handled
    // before the text body read below (which would fail on binary data).
    if matches!(route, Route::ImportUpload) {
        return handle_import_upload(request, state, url);
    }

    let mut body_text = String::new();
    if matches!(method, Method::Post | Method::Delete | Method::Put | Method::Patch) {
        match read_body(&mut request) {
            Ok(s) => body_text = s,
            Err(e) => {
                warn!("Failed to read body: {e}");
                let resp = error_response("could not read request body");
                return Ok(request.respond(resp)?);
            }
        }
    }
    debug!("Body: {}", body_text);

    let query_params = parse_query(url);

    // Clone the Arc so async routes can spawn workers that retain their
    // own handle after we lock the original Arc into a MutexGuard.
    let arc_for_async = Arc::clone(&state);

    let mut state = match state.lock() {
        Ok(s) => s,
        Err(p) => {
            error!("State mutex poisoned: {p}");
            let resp = error_response("internal state error");
            return Ok(request.respond(resp)?);
        }
    };

    let response = match route {
        Route::Help => unreachable!(),
        // `/import/upload` is intercepted before the JSON body read.
        Route::ImportUpload => unreachable!("/import/upload is intercepted before this match"),
        // /auth/token and /auth/pair are intercepted at the top of
        // `handle()` (before the auth gate) and short-circuited with an
        // explicit `return`. After that gate they cannot reach this
        // dispatch block, so the arms below are defensive.
        Route::AuthTokenGet | Route::AuthPair => unreachable!(
            "/auth/token and /auth/pair are intercepted before this match"
        ),

        Route::Songs => {
            let q = query_params.get("q").map(|s| s.as_str());
            let min_rating = query_params
                .get("min_rating")
                .and_then(|s| s.parse::<i64>().ok());
            let sort = query_params.get("sort").map(|s| s.as_str());
            json_response(200, &serde_json::json!({
                "songs": state.list_songs_filtered(q, min_rating, sort),
            }))
        }

        Route::Albums => json_response(200, &serde_json::json!({
            "albums": state.group_albums(),
        })),

        Route::SongCover(id) => {
            let path = state.song_by_id(id).map(|s| s.path);
            drop(state);
            match path {
                Some(p) => match metadata::read_cover_art(&p) {
                    Some((bytes, mime)) => binary_response(200, &mime, bytes),
                    None => json_response(
                        404,
                        &ApiError {
                            error: format!("no cover art for song {id}"),
                        },
                    ),
                },
                None => json_response(
                    404,
                    &ApiError {
                        error: format!("song not found: {id}"),
                    },
                ),
            }
        }

        Route::SongRating(id) => match rating_from_body(&body_text) {
            Ok(rating) => match state.set_rating(Some(id), None, rating) {
                Ok(song) => json_response(200, &song),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::Rate => {
            let body_value = parse_body(&body_text).ok();
            let song_id = body_value
                .as_ref()
                .and_then(|v| v.get("song_id").and_then(|x| x.as_i64()));
            let query = body_value.as_ref().and_then(|v| {
                for key in ["query", "name", "song", "q"] {
                    if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
                        if !s.is_empty() {
                            return Some(s.to_string());
                        }
                    }
                }
                None
            });
            match rating_from_body(&body_text) {
                Ok(rating) => match state.set_rating(song_id, query.as_deref(), rating) {
                    Ok(song) => json_response(200, &song),
                    Err(e) => error_response(e),
                },
                Err(e) => error_response(e),
            }
        }

        Route::SongDetail(id) => match state.all_songs().into_iter().find(|s| s.id == id) {
            Some(song) => json_response(200, &song),
            None => json_response(
                404,
                &ApiError {
                    error: format!("song not found: {id}"),
                },
            ),
        },

        Route::MetadataStatus => json_response(200, &metadata::status_summary()),

        Route::MetadataSettingsGet => json_response(200, &metadata::current_config()),

        Route::MetadataSettingsSet => match serde_json::from_str::<MetadataConfig>(&body_text) {
            Ok(new_cfg) => {
                let cfg = MetadataConfig {
                    acoustid_api_key: new_cfg.acoustid_api_key.trim().to_string(),
                    min_confidence: new_cfg.min_confidence.clamp(0.0, 1.0),
                    ..new_cfg
                };
                match crate::config::Config::save_metadata(&cfg) {
                    Ok(()) => {
                        metadata::set_config(&cfg);
                        info!("Metadata settings updated");
                        json_response(200, &cfg)
                    }
                    Err(e) => error_response(format!("could not save config: {e}")),
                }
            }
            Err(e) => error_response(format!("invalid settings body: {e}")),
        },

        Route::MetadataTest => {
            let service = parse_body(&body_text)
                .ok()
                .and_then(|v| {
                    v.get("service")
                        .and_then(|s| s.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            // The probe can take up to the HTTP timeout; never hold the
            // daemon state lock across it.
            drop(state);
            match metadata::test_service(&service) {
                Ok(message) => json_response(200, &serde_json::json!({
                    "ok": true, "message": message,
                })),
                Err(message) => json_response(200, &serde_json::json!({
                    "ok": false, "message": message,
                })),
            }
        }

        Route::MetadataScanStart => {
            let force = parse_body(&body_text)
                .ok()
                .and_then(|v| v.get("force").and_then(|f| f.as_bool()))
                .unwrap_or(false);
            match scan::start(force) {
                Ok(st) => json_response(202, &st),
                Err(e) => json_response(409, &ApiError { error: e }),
            }
        }

        Route::MetadataScanStatus => json_response(200, &scan::status()),

        Route::MetadataScanCancel => {
            let cancelled = scan::cancel();
            json_response(200, &serde_json::json!({ "cancelled": cancelled }))
        }

        Route::MetadataRecognize => match metadata_target_from_body(&state, &body_text) {
            Ok((id, _name, force)) => {
                metadata::spawn_recognize(id, force);
                json_response(
                    202,
                    &serde_json::json!({ "queued": true, "song_id": id }),
                )
            }
            Err(e) => error_response(e),
        },

        Route::MetadataSync => match metadata_target_from_body(&state, &body_text) {
            Ok((id, _name, _force)) => {
                metadata::spawn_sync_to_file(id);
                json_response(
                    202,
                    &serde_json::json!({ "queued": true, "song_id": id }),
                )
            }
            Err(e) => error_response(e),
        },

        Route::Search => match query_or_body(&query_params, &body_text) {
            Ok(q) => match state.search(&q) {
                Some(song) => json_response(200, &song),
                None => json_response(404, &ApiError {
                    error: format!("song not found: {q}"),
                }),
            },
            Err(e) => error_response(e),
        },

        Route::SearchAll => match query_or_body(&query_params, &body_text) {
            Ok(q) => json_response(200, &serde_json::json!({
                "matches": state.search_all(&q),
            })),
            Err(e) => error_response(e),
        },

        Route::SearchYt => match query_or_body(&query_params, &body_text) {
            Ok(q) => {
                let limit = query_params
                    .get("limit")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(state.search_count);
                // Release the synchronous state guard BEFORE calling
                // search_yt_sync — yt-dlp can take 30+ seconds on a slow
                // network and holding the daemon mutex here would freeze
                // every other endpoint (including the GUI's `/init`,
                // `/downloads`, `/now-playing` polls) for the entire
                // duration. Mirrors the drop-then-call pattern that
                // `init_sync` already uses.
                drop(state);
                match DaemonState::search_yt_sync(&q, limit) {
                    Ok(results) => json_response(200, &serde_json::json!({
                        "query": q,
                        "limit": limit,
                        "results": results,
                    })),
                    Err(e) => error_response(e),
                }
            }
            Err(e) => error_response(e),
        },

        Route::SearchYtRanked => match query_or_body(&query_params, &body_text) {
            Ok(q) => {
                let limit = query_params
                    .get("limit")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(state.search_count);
                // Same lock-drop reasoning as `/search/yt` — parallel
                // yt-dlp invocations can reach 30s+ each before they
                // return, and we don't want to keep the state mutex for
                // the duration.
                drop(state);
                match rank_query(&q, limit) {
                    Ok(ranked) => json_response(200, &serde_json::json!({
                        "query": q,
                        "limit": limit,
                        "results": ranked,
                    })),
                    Err(e) => error_response(e),
                }
            }
            Err(e) => error_response(e),
        },

        Route::Pick => match query_or_body(&query_params, &body_text) {
            Ok(q) => {
                let limit = query_params
                    .get("limit")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(state.search_count);
                let margin = query_params
                    .get("margin")
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(AUTO_PICK_MARGIN);
                drop(state);
                match pick_best(&q, limit, margin) {
                    Ok(resp) => json_response(200, &resp),
                    Err(e) => error_response(e),
                }
            }
            Err(e) => error_response(e),
        },

        Route::Queue => json_response(200, &serde_json::json!({
            "queue": state.queue,
            "current": state.current,
            "repeat": state.repeat_mode.as_str(),
            "mode": if state.smart.active { "smart" } else { "normal" },
            "smart": state.smart.active,
        })),

        Route::SmartGet => json_response(200, &state.smart_status()),

        Route::SmartStart => match state.start_smart() {
            Ok(status) => json_response(200, &status),
            Err(e) => error_response(e),
        },

        Route::SmartStop => json_response(200, &state.stop_smart()),

        Route::SmartScores => json_response(200, &serde_json::json!({
            "songs": state.smart_scores(),
        })),

        Route::NowPlaying => json_response_now_playing(&state),

        Route::Downloads => json_response(200, &serde_json::json!({
            "downloads": state.list_downloads(),
        })),

        Route::DownloadRetry => {
            let job_id = parse_body(&body_text)
                .ok()
                .and_then(|v| v.get("id").and_then(|x| x.as_i64()));
            match job_id {
                Some(id) => {
                    // Re-queueing re-locks the state to register the new job,
                    // so release the outer guard first (same reason as
                    // `/init`).
                    drop(state);
                    match retry_download(&arc_for_async, id) {
                        Ok(new_id) => json_response(
                            202,
                            &serde_json::json!({
                                "job_id": new_id,
                                "status": "queued",
                                "retried_from": id,
                            }),
                        ),
                        Err(e) => error_response(e),
                    }
                }
                None => error_response("missing 'id' in body"),
            }
        }

        Route::History => {
            let limit: usize = query_params
                .get("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(50);
            json_response(200, &serde_json::json!({
                "history": state.list_history(limit),
            }))
        }

        Route::Stats => json_response(200, &state.stats()),

        Route::Play => match query_or_body(&query_params, &body_text) {
            Ok(q) => match state.play(&q) {
                Ok(song) => json_response(200, &song),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::Add => match query_or_body(&query_params, &body_text) {
            Ok(q) => match state.add(&q) {
                Ok(song) => json_response(200, &song),
                Err(e) => json_response(
                    if e.contains("queue full") { 413 } else { 400 },
                    &ApiError { error: e },
                ),
            },
            Err(e) => error_response(e),
        },

        Route::Del => match query_or_body(&query_params, &body_text) {
            Ok(q) => match state.delete(&q) {
                Ok(song) => json_response(200, &song),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::InitAsync => match name_and_url_from_body(&body_text) {
            Ok((song, url)) => {
                let source = match url {
                    Some(u) => u,
                    None => format!("ytsearch1:{song}"),
                };
                // Release the synchronous state guard BEFORE calling
                // init_async — it re-locks the same `Arc<Mutex<DaemonState>>`
                // from this very thread to register the new job and spawn
                // the worker. `std::sync::Mutex` is not reentrant; without
                // this drop the second `lock()` hangs tiny_http's single
                // request thread, which in turn stalls every subsequent
                // request (including /downloads polling in the GUI).
                drop(state);
                let id = init_async(&arc_for_async, song, source);
                json_response(202, &serde_json::json!({
                    "job_id": id,
                    "status": "queued",
                }))
            }
            Err(e) => error_response(e),
        },

        Route::InitBatch => match songs_from_body(&body_text) {
            Ok(songs) => {
                // Same reasoning as `/init`: init_batch → init_async, so
                // the outer state guard must be released before we enter
                // the helper.
                drop(state);
                let ids = init_batch(&arc_for_async, songs);
                json_response(202, &serde_json::json!({
                    "job_ids": ids,
                }))
            }
            Err(e) => error_response(e),
        },

        Route::Import => match import_paths_from_body(&body_text) {
            Ok(paths) => {
                // Per-file failures are collected, so a single unreadable
                // path never rejects the whole batch. The library copy is
                // local disk I/O (no network), so holding the state guard
                // here is cheap compared to the yt-dlp routes above.
                let (imported, failed) = state.import_files(paths);
                let new_ids: Vec<i64> = imported.iter().map(|s| s.id).collect();
                let response = json_response(
                    200,
                    &serde_json::json!({ "imported": imported, "failed": failed }),
                );
                // Recognition runs after the import response has been
                // assembled and the state guard is dropped; with no API
                // key configured this is a cheap no-op.
                drop(state);
                for id in new_ids {
                    metadata::maybe_recognize_async(id);
                }
                response
            }
            Err(e) => error_response(e),
        },

        Route::PlayAll => match state.play_all_random() {
            Ok(len) => json_response(
                200,
                &serde_json::json!({ "queued": len }),
            ),
            Err(e) => error_response(e),
        },

        Route::Skip => match state.skip() {
            // `skip()` owns the whole transition: records the skipped
            // listening event (for analytics/Smart), stops the audio engine,
            // clears `current`. The response names the song that WAS playing.
            Ok(Some(s)) => json_response(200, &serde_json::json!({ "skipped": s })),
            Ok(None) => json_response(200, &serde_json::json!({"skipped": null})),
            Err(e) => error_response(e),
        }

        Route::QueueRemove => match pos_from_body(&body_text) {
            Ok(pos) => match state.remove_from_queue(pos) {
                Ok(song) => json_response(
                    200,
                    &serde_json::json!({ "removed": song, "len": state.queue.len() }),
                ),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::QueueJump => match pos_from_body(&body_text) {
            Ok(pos) => match state.jump_to(pos) {
                Ok(song) => json_response(
                    200,
                    &serde_json::json!({ "playing": song, "len": state.queue.len() }),
                ),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::QueueReorder => match reorder_from_body(&body_text) {
            Ok((from, to)) => match state.reorder_queue(from, to) {
                Ok(()) => json_response(
                    200,
                    &serde_json::json!({"reordered": true, "len": state.queue.len()}),
                ),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::QueueShuffle => match state.shuffle_queue() {
            Ok(()) => json_response(200, &serde_json::json!({"shuffled": true, "len": state.queue.len()})),
            Err(e) => error_response(e),
        },

        Route::QueueClear => match state.clear_queue() {
            Ok(()) => json_response(200, &serde_json::json!({"cleared": true})),
            Err(e) => error_response(e),
        },

        Route::Audio(method) => handle_audio_route(&state, method, &body_text),

        Route::RepeatGet => json_response(200, &serde_json::json!({
            "mode": state.repeat_mode.as_str(),
        })),

        Route::RepeatSet => match mode_from_body_or_default(&body_text) {
            Ok(mode) => {
                state.repeat_mode = mode;
                if matches!(mode, RepeatMode::All) && state.cycle_snapshot.is_empty() {
                    state.cycle_snapshot = state.queue.clone();
                }
                info!("Repeat mode set to {}", mode.as_str());
                json_response(200, &serde_json::json!({"mode": mode.as_str()}))
            }
            Err(e) => error_response(e),
        },

        Route::VolumeGet => {
            let snap = state.audio_handle.snapshot();
            json_response(200, &serde_json::json!({
                "volume": snap.volume,
                "playing": snap.playing,
                "paused": snap.paused,
            }))
        }

        Route::VolumeSet => match vol_from_body(&body_text) {
            Ok(v) => {
                state.audio_handle.send(AudioCmd::SetVolume(v));
                json_response(200, &serde_json::json!({
                    "volume": state.audio_handle.snapshot().volume,
                    "ok": true,
                }))
            }
            Err(e) => error_response(e),
        },

        Route::PlaylistsList => json_response(200, &state.list_playlists()),

        Route::PlaylistCreate => match name_from_body(&body_text) {
            Ok(name) => match state.create_playlist(&name) {
                Ok(pl) => json_response(200, &pl),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::PlaylistGet(name) => match state.get_playlist(&name) {
            Ok(pl) => json_response(200, &pl),
            Err(e) => error_response(e),
        },

        Route::PlaylistRename(name) => match new_name_from_body(&body_text) {
            Ok(new_name) => match state.rename_playlist(&name, &new_name) {
                Ok(pl) => json_response(200, &pl),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::PlaylistDelete(name) => match state.delete_playlist(&name) {
            Ok(()) => json_response(200, &serde_json::json!({"deleted": name})),
            Err(e) => error_response(e),
        },

        Route::PlaylistAdd(name) => match query_or_body(&query_params, &body_text) {
            Ok(q) => match state.add_to_playlist(&name, &q) {
                Ok((pl, song)) => json_response(200, &serde_json::json!({
                    "playlist": pl,
                    "added": song,
                })),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::PlaylistPlay(name) => match state.play_playlist(&name) {
            Ok(pl) => {
                state.cycle_snapshot = pl.songs.clone();
                json_response(200, &pl)
            }
            Err(e) => error_response(e),
        },

        Route::PlaylistRemoveSong(name, id) => match state.remove_from_playlist(&name, id) {
            Ok(pl) => json_response(200, &pl),
            Err(e) => error_response(e),
        },

        Route::PlaylistReorder(name) => match reorder_from_body(&body_text) {
            Ok((from, to)) => match state.reorder_playlist(&name, from, to) {
                Ok(pl) => json_response(200, &pl),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::PlaylistDuplicate(name) => match new_name_from_body(&body_text) {
            Ok(new_name) => match state.duplicate_playlist(&name, &new_name) {
                Ok(pl) => json_response(200, &pl),
                Err(e) => error_response(e),
            },
            Err(e) => error_response(e),
        },

        Route::SmartPlaylistsList => json_response(200, &state.list_smart_playlists()),

        Route::SmartPlaylistCreate => {
            let v = match parse_body(&body_text) {
                Ok(v) => v,
                Err(e) => {
                    let resp = error_response(format!("invalid JSON body: {e}"));
                    return Ok(request.respond(resp)?);
                }
            };
            let Some(name) = v.get("name").and_then(|x| x.as_str()).map(str::to_string) else {
                let resp = error_response("missing 'name' in body");
                return Ok(request.respond(resp)?);
            };
            let rules = match smart_rules_from_value(v.get("rules")) {
                Ok(r) => r,
                Err(e) => {
                    let resp = error_response(e);
                    return Ok(request.respond(resp)?);
                }
            };
            match state.save_smart_playlist(&name, &rules) {
                Ok(pl) => json_response(200, &pl),
                Err(e) => error_response(e),
            }
        }

        Route::SmartPlaylistGet(name) => match state.get_smart_playlist(&name) {
            Ok(pl) => json_response(200, &pl),
            Err(e) => error_response(e),
        },

        Route::SmartPlaylistUpdate(name) => {
            let v = match parse_body(&body_text) {
                Ok(v) => v,
                Err(e) => {
                    let resp = error_response(format!("invalid JSON body: {e}"));
                    return Ok(request.respond(resp)?);
                }
            };
            let new_name = v
                .get("name")
                .and_then(|x| x.as_str())
                .map(str::to_string)
                .filter(|n| !n.trim().is_empty());
            let rules = if v.get("rules").is_some() {
                match smart_rules_from_value(v.get("rules")) {
                    Ok(r) => Some(r),
                    Err(e) => {
                        let resp = error_response(e);
                        return Ok(request.respond(resp)?);
                    }
                }
            } else {
                None
            };
            match state.update_smart_playlist(&name, new_name.as_deref(), rules.as_ref()) {
                Ok(pl) => json_response(200, &pl),
                Err(e) => error_response(e),
            }
        }

        Route::SmartPlaylistDelete(name) => match state.delete_smart_playlist(&name) {
            Ok(()) => json_response(200, &serde_json::json!({"deleted": name})),
            Err(e) => error_response(e),
        },

        Route::SmartPlaylistPlay(name) => match state.play_smart_playlist(&name) {
            Ok(pl) => json_response(200, &pl),
            Err(e) => error_response(e),
        },

        Route::NotFound => json_response(404, &ApiError {
            error: format!("no route for {method} {path}"),
        }),
    };

    Ok(request.respond(response)?)
}

fn json_response_now_playing(state: &DaemonState) -> Response<std::io::Cursor<Vec<u8>>> {
    let snap = state.audio_handle.snapshot();
    let current_duration = state.current.as_ref().and_then(|c| c.duration_secs);
    let duration = snap.duration_secs.or(current_duration);
    json_response(
        200,
        &serde_json::json!({
            "current": state.current,
            "queue_len": state.queue.len(),
            "elapsed_secs": snap.elapsed_secs(),
            "duration_secs": duration,
            "paused": snap.paused,
            "playing": snap.playing,
            "volume": snap.volume,
            "repeat": state.repeat_mode.as_str(),
            "mode": if state.smart.active { "smart" } else { "normal" },
            "smart": state.smart.active,
        }),
    )
}

fn handle_auth_token(
    request: Request,
    auth_token: &Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    if !auth::is_local_request(&request) {
        let resp = json_response(
            403,
            &ApiError {
                error: "/auth/token is reachable only from loopback".to_string(),
            },
        );
        return Ok(request.respond(resp)?);
    }
    match auth_token.as_deref() {
        Some(t) => {
            let resp = json_response(200, &serde_json::json!({ "token": t }));
            Ok(request.respond(resp)?)
        }
        None => {
            // No token configured → authentication is off. We expose
            // this explicitly so the CLI knows not to bother retrying.
            let resp = json_response(
                404,
                &ApiError {
                    error: "authentication disabled (no token configured)".to_string(),
                },
            );
            Ok(request.respond(resp)?)
        }
    }
}

fn handle_auth_pair(
    request: Request,
    auth_token: &Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    if !auth::is_local_request(&request) {
        let resp = json_response(
            403,
            &ApiError {
                error: "/auth/pair is reachable only from loopback".to_string(),
            },
        );
        return Ok(request.respond(resp)?);
    }
    // The full pairing endpoint can in future rotate / generate /
    // revoke. Today it mirrors /auth/token: token is generated at
    // daemon startup and persists in `~/.sjn/music/config.toml`, so
    // there is nothing to do here. The endpoint still exists so future
    // servers can extend it without a CLI breaking change.
    match auth_token.as_deref() {
        Some(t) => {
            let resp = json_response(200, &serde_json::json!({ "token": t }));
            Ok(request.respond(resp)?)
        }
        None => {
            let resp = json_response(
                404,
                &ApiError {
                    error: "authentication disabled (no token configured)".to_string(),
                },
            );
            Ok(request.respond(resp)?)
        }
    }
}

#[derive(Debug)]
enum AudioRoute {
    Pause,
    Resume,
    Seek,
}

fn handle_audio_route(
    state: &DaemonState,
    route: AudioRoute,
    body: &str,
) -> Response<std::io::Cursor<Vec<u8>>> {
    match route {
        AudioRoute::Pause => {
            state.audio_handle.send(AudioCmd::Pause);
            json_response(200, &serde_json::json!({"ok": true, "label": "pause"}))
        }
        AudioRoute::Resume => {
            state.audio_handle.send(AudioCmd::Resume);
            json_response(200, &serde_json::json!({"ok": true, "label": "resume"}))
        }
        AudioRoute::Seek => match secs_from_body(body) {
            Ok(s) => {
                state.audio_handle.send(AudioCmd::Seek(s));
                json_response(200, &serde_json::json!({"ok": true, "label": "seek", "secs": s}))
            }
            Err(e) => error_response(e),
        },
    }
}

#[derive(Debug)]
enum Route {
    Help,
    AuthTokenGet,
    AuthPair,
    Songs,
    SongDetail(i64),
    SongCover(i64),
    Albums,
    SongRating(i64),
    Rate,
    MetadataStatus,
    MetadataSettingsGet,
    MetadataSettingsSet,
    MetadataTest,
    MetadataScanStart,
    MetadataScanStatus,
    MetadataScanCancel,
    MetadataRecognize,
    MetadataSync,
    Search,
    SearchAll,
    SearchYt,
    SearchYtRanked,
    Pick,
    Queue,
    NowPlaying,
    Downloads,
    DownloadRetry,
    History,
    Stats,
    SmartGet,
    SmartStart,
    SmartStop,
    SmartScores,
    Play,
    Add,
    Del,
    InitAsync,
    InitBatch,
    Import,
    ImportUpload,
    PlayAll,
    Skip,
    QueueShuffle,
    QueueClear,
    QueueRemove,
    QueueJump,
    QueueReorder,
    Audio(AudioRoute),
    RepeatGet,
    RepeatSet,
    VolumeGet,
    VolumeSet,
    PlaylistsList,
    PlaylistCreate,
    PlaylistGet(String),
    PlaylistRename(String),
    PlaylistDelete(String),
    PlaylistAdd(String),
    PlaylistPlay(String),
    PlaylistRemoveSong(String, i64),
    PlaylistReorder(String),
    PlaylistDuplicate(String),
    SmartPlaylistsList,
    SmartPlaylistCreate,
    SmartPlaylistGet(String),
    SmartPlaylistUpdate(String),
    SmartPlaylistDelete(String),
    SmartPlaylistPlay(String),
    NotFound,
}

fn route_for(method: &Method, path: &str) -> Route {
    let p = path.trim_end_matches('/');
    match (method, p) {
        (Method::Get, "") | (Method::Get, "/help") => Route::Help,
        (Method::Get, "/auth/token") => Route::AuthTokenGet,
        (Method::Post, "/auth/pair") => Route::AuthPair,
        (Method::Get, "/songs") => Route::Songs,
        (Method::Post, path) if path.starts_with("/songs/") && path.ends_with("/rating") => {
            let rest = &path["/songs/".len()..path.len() - "/rating".len()];
            rest.parse::<i64>().map(Route::SongRating).unwrap_or(Route::NotFound)
        }
        (Method::Get, path) if path.starts_with("/songs/") => path["/songs/".len()..]
            .parse::<i64>()
            .map(Route::SongDetail)
            .unwrap_or(Route::NotFound),
        (Method::Post, "/rate") => Route::Rate,
        (Method::Get, "/albums") => Route::Albums,
        (Method::Get, path) if path.starts_with("/songs/") && path.ends_with("/cover") => {
            let rest = &path["/songs/".len()..path.len() - "/cover".len()];
            rest.parse::<i64>().map(Route::SongCover).unwrap_or(Route::NotFound)
        }
        (Method::Get, "/metadata/status") => Route::MetadataStatus,
        (Method::Get, "/metadata/settings") => Route::MetadataSettingsGet,
        (Method::Post, "/metadata/settings") => Route::MetadataSettingsSet,
        (Method::Post, "/metadata/test") => Route::MetadataTest,
        (Method::Post, "/metadata/scan") => Route::MetadataScanStart,
        (Method::Get, "/metadata/scan") => Route::MetadataScanStatus,
        (Method::Post, "/metadata/scan/cancel") => Route::MetadataScanCancel,
        (Method::Post, "/metadata/recognize") => Route::MetadataRecognize,
        (Method::Post, "/metadata/sync") => Route::MetadataSync,
        (m, "/search") if matches!(m, Method::Get | Method::Post) => Route::Search,
        (Method::Get, "/search/all") => Route::SearchAll,
        (Method::Get, "/search/yt/ranked") => Route::SearchYtRanked,
        (Method::Get, "/pick") => Route::Pick,
        (Method::Get, "/search/yt") => Route::SearchYt,
        (Method::Get, "/queue") => Route::Queue,
        (Method::Get, "/now-playing") => Route::NowPlaying,
        (Method::Get, "/downloads") => Route::Downloads,
        (Method::Post, "/downloads/retry") => Route::DownloadRetry,
        (Method::Get, "/history") => Route::History,
        (Method::Get, "/stats") => Route::Stats,
        (Method::Get, "/smart") => Route::SmartGet,
        (Method::Post, "/smart") => Route::SmartStart,
        (Method::Post, "/smart/stop") => Route::SmartStop,
        (Method::Get, "/smart/scores") => Route::SmartScores,
        (Method::Post, "/add") => Route::Add,
        (Method::Post, "/del") => Route::Del,
        (Method::Post, "/init") => Route::InitAsync,
        (Method::Post, "/init/batch") => Route::InitBatch,
        (Method::Post, "/import/upload") => Route::ImportUpload,
        (Method::Post, "/import") => Route::Import,
        (Method::Post, "/play/all") => Route::PlayAll,
        (Method::Post, "/skip") => Route::Skip,
        (Method::Post, "/queue/shuffle") => Route::QueueShuffle,
        (Method::Post, "/queue/clear") => Route::QueueClear,
        (Method::Post, "/queue/remove") => Route::QueueRemove,
        (Method::Post, "/queue/jump") => Route::QueueJump,
        (Method::Post, "/queue/reorder") => Route::QueueReorder,
        (Method::Post, "/play") => Route::Play,
        (Method::Post, "/pause") => Route::Audio(AudioRoute::Pause),
        (Method::Post, "/resume") => Route::Audio(AudioRoute::Resume),
        (Method::Post, "/seek") => Route::Audio(AudioRoute::Seek),
        (Method::Get, "/repeat") => Route::RepeatGet,
        (Method::Post, "/repeat") => Route::RepeatSet,
        (Method::Get, "/volume") => Route::VolumeGet,
        (Method::Post, "/volume") => Route::VolumeSet,
        (Method::Get, "/playlists") => Route::PlaylistsList,
        (Method::Post, "/playlists") => Route::PlaylistCreate,
        (Method::Get, path) if path.starts_with("/playlists/") => {
            playlist_get_route(path)
        }
        (Method::Patch, path) if path.starts_with("/playlists/") => {
            let rest = strip_prefix("/playlists/", path);
            let (name, suffix) = split_playlist_suffix(rest);
            match suffix {
                "" => Route::PlaylistRename(name),
                _ => Route::NotFound,
            }
        }
        (Method::Delete, path) if path.starts_with("/playlists/") => {
            let rest = strip_prefix("/playlists/", path);
            if let Some((name, id)) = split_song_path(rest) {
                return Route::PlaylistRemoveSong(name, id);
            }
            Route::PlaylistDelete(rest.to_string())
        }
        (Method::Post, path) if path.starts_with("/playlists/") => {
            let rest = strip_prefix("/playlists/", path);
            let (name, suffix) = split_playlist_suffix(rest);
            match suffix {
                "/add" => Route::PlaylistAdd(name),
                "/play" => Route::PlaylistPlay(name),
                "/reorder" => Route::PlaylistReorder(name),
                "/duplicate" => Route::PlaylistDuplicate(name),
                _ => Route::NotFound,
            }
        }
        (Method::Get, "/smart-playlists") => Route::SmartPlaylistsList,
        (Method::Post, "/smart-playlists") => Route::SmartPlaylistCreate,
        (Method::Post, path)
            if path.starts_with("/smart-playlists/") && path.ends_with("/play") =>
        {
            let rest = &path["/smart-playlists/".len()..path.len() - "/play".len()];
            Route::SmartPlaylistPlay(urldecode(rest))
        }
        (Method::Get, path) if path.starts_with("/smart-playlists/") => {
            Route::SmartPlaylistGet(urldecode(strip_prefix("/smart-playlists/", path)))
        }
        (Method::Patch, path) if path.starts_with("/smart-playlists/") => {
            Route::SmartPlaylistUpdate(urldecode(strip_prefix("/smart-playlists/", path)))
        }
        (Method::Delete, path) if path.starts_with("/smart-playlists/") => {
            Route::SmartPlaylistDelete(urldecode(strip_prefix("/smart-playlists/", path)))
        }
        _ => Route::NotFound,
    }
}

fn playlist_get_route(path: &str) -> Route {
    let rest = strip_prefix("/playlists/", path);
    let (name, suffix) = split_playlist_suffix(rest);
    match suffix {
        "/add" | "/play" | "/reorder" | "/duplicate" => Route::NotFound,
        "" => Route::PlaylistGet(name),
        _ => Route::NotFound,
    }
}

fn strip_prefix<'a>(prefix: &str, s: &'a str) -> &'a str {
    &s[prefix.len()..]
}

fn split_playlist_suffix(rest: &str) -> (String, &'static str) {
    for suf in ["/duplicate", "/reorder", "/add", "/play"] {
        if let Some(name) = rest.strip_suffix(suf) {
            return (name.to_string(), suf);
        }
    }
    (rest.to_string(), "")
}

fn split_song_path(rest: &str) -> Option<(String, i64)> {
    let idx = rest.find("/songs/")?;
    let name = &rest[..idx];
    let tail = &rest[idx + "/songs/".len()..];
    let id: i64 = tail.parse().ok()?;
    Some((name.to_string(), id))
}

fn parse_query(url: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    if let Some(q) = url.split('?').nth(1) {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                out.insert(urldecode(k), urldecode(v));
            }
        }
    }
    out
}

fn urldecode(s: &str) -> String {
    use percent_encoding::percent_decode_str;
    percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
        .replace('+', " ")
}

fn query_or_body(
    query_params: &std::collections::HashMap<String, String>,
    body: &str,
) -> Result<String, String> {
    if let Some(q) = query_params.get("q") {
        if !q.is_empty() {
            return Ok(q.clone());
        }
    }
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    if let Some(obj) = v.as_object() {
        for key in ["query", "name", "song", "q"] {
            if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
                if !s.is_empty() {
                    return Ok(s.to_string());
                }
            }
        }
    }
    Err("missing 'query' parameter".to_string())
}

/// Resolve a metadata action target from `{song_id}` or a search query.
/// Returns `(id, name, force)`. Resolution uses the in-memory/DB song list,
/// so the caller can accept either a GUI-selected id or a CLI query.
fn metadata_target_from_body(
    state: &DaemonState,
    body: &str,
) -> Result<(i64, String, bool), String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    let force = v
        .get("force")
        .and_then(|f| f.as_bool())
        .unwrap_or(false);
    if let Some(id) = v.get("song_id").and_then(|x| x.as_i64()) {
        let song = state
            .all_songs()
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| format!("song not found: {id}"))?;
        return Ok((song.id, song.name, force));
    }
    for key in ["query", "name", "song"] {
        if let Some(q) = v
            .get(key)
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let song = state
                .search(q)
                .ok_or_else(|| format!("song not found: {q}"))?;
            return Ok((song.id, song.name, force));
        }
    }
    Err("missing 'song_id' or 'query' in body".to_string())
}

/// Decode the `rules` field of a smart-playlist body. Accepts an object or a
/// JSON-encoded string; absent/null means an empty rule set.
fn smart_rules_from_value(v: Option<&serde_json::Value>) -> Result<SmartPlaylistRules, String> {
    match v {
        None | Some(serde_json::Value::Null) => Ok(SmartPlaylistRules::default()),
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str::<SmartPlaylistRules>(s)
                .map_err(|e| format!("invalid rules JSON: {e}"))
        }
        Some(other) => serde_json::from_value::<SmartPlaylistRules>(other.clone())
            .map_err(|e| format!("invalid rules: {e}")),
    }
}

fn rating_from_body(body: &str) -> Result<i64, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    if let Some(obj) = v.as_object() {
        for key in ["rating", "stars", "value"] {
            if let Some(n) = obj.get(key).and_then(|x| x.as_i64()) {
                return Ok(n);
            }
        }
    }
    Err("missing 'rating' (0..5) in body".to_string())
}

fn name_from_body(body: &str) -> Result<String, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    if let Some(obj) = v.as_object() {
        for key in ["name", "song", "query"] {
            if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
                if !s.is_empty() {
                    return Ok(s.to_string());
                }
            }
        }
    }
    Err("missing 'name' or 'song' in body".to_string())
}

/// Parse `/init` bodies that may carry an explicit download URL selected via
/// the search picker. `name`/`song`/`query` resolve to the display/storage
/// name; `url` is optional and falls back to `ytsearch1:NAME` on the caller
/// side (kept here as `None` for clarity rather than pre-formatted).
fn name_and_url_from_body(body: &str) -> Result<(String, Option<String>), String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    let url = v
        .as_object()
        .and_then(|obj| obj.get("url"))
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let name = v
        .as_object()
        .and_then(|obj| {
            for key in ["name", "song", "query"] {
                if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
                    let s = s.trim();
                    if !s.is_empty() {
                        return Some(s.to_string());
                    }
                }
            }
            None
        })
        // A URL-only request is valid: derive the display/storage name from
        // the file component. Direct audio URLs are validated later by the
        // download worker.
        .or_else(|| url.as_deref().map(crate::remote::derive_name_from_url))
        .ok_or_else(|| "missing 'name' or 'url' in body".to_string())?;
    Ok((name, url))
}

/// Parse `/import` bodies: a single `path`/`file` string or a
/// `paths`/`files` array. Paths are resolved by the daemon process, so
/// clients talking to a remote daemon must send paths that exist there.
fn import_paths_from_body(body: &str) -> Result<Vec<String>, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    if let Some(arr) = v
        .get("paths")
        .or_else(|| v.get("files"))
        .and_then(|x| x.as_array())
    {
        let out: Vec<String> = arr
            .iter()
            .filter_map(|s| s.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !out.is_empty() {
            return Ok(out);
        }
    }
    if let Some(s) = v
        .get("path")
        .or_else(|| v.get("file"))
        .and_then(|x| x.as_str())
    {
        let s = s.trim();
        if !s.is_empty() {
            return Ok(vec![s.to_string()]);
        }
    }
    Err("missing 'path' (or 'paths' array) in body".to_string())
}

fn songs_from_body(body: &str) -> Result<Vec<String>, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    if let Some(arr) = v.get("songs").and_then(|x| x.as_array()) {
        let mut out = Vec::with_capacity(arr.len());
        for s in arr {
            if let Some(s) = s.as_str() {
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    Err("missing 'songs' array in body".to_string())
}

fn new_name_from_body(body: &str) -> Result<String, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    if let Some(obj) = v.as_object() {
        for key in ["name", "new_name"] {
            if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
                if !s.is_empty() {
                    return Ok(s.to_string());
                }
            }
        }
    }
    Err("missing 'name' in body".to_string())
}

fn secs_from_body(body: &str) -> Result<f64, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    if let Some(obj) = v.as_object() {
        for key in ["secs", "seconds", "pos", "position"] {
            if let Some(s) = obj.get(key) {
                if let Some(n) = s.as_f64() {
                    return Ok(n);
                }
                if let Some(n) = s.as_i64() {
                    return Ok(n as f64);
                }
            }
        }
    }
    Err("missing 'secs' in body".to_string())
}

fn vol_from_body(body: &str) -> Result<f32, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    let obj = v.as_object().ok_or_else(|| "expected JSON object".to_string())?;
    for key in ["vol", "volume", "v"] {
        if let Some(s) = obj.get(key) {
            if let Some(n) = s.as_f64() {
                return Ok(n as f32);
            }
            if let Some(n) = s.as_i64() {
                return Ok(n as f32);
            }
        }
    }
    Err("missing 'volume' in body".to_string())
}

fn mode_from_body_or_default(body: &str) -> Result<RepeatMode, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| "expected JSON object".to_string())?;
    for key in ["mode", "name"] {
        if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
            return RepeatMode::parse(s).ok_or_else(|| format!("invalid mode: {s}"));
        }
    }
    Err("missing 'mode' in body".to_string())
}

/// Parse a 1-based queue position from the body. Accepts `pos` or the
/// longer spellings so the CLI/GUI don't need to agree on one key.
fn pos_from_body(body: &str) -> Result<usize, String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| "expected JSON object".to_string())?;
    for key in ["pos", "position", "index"] {
        if let Some(n) = obj.get(key) {
            if let Some(i) = n.as_i64() {
                if i >= 1 {
                    return Ok(i as usize);
                }
                return Err("positions are 1-based".to_string());
            }
        }
    }
    Err("missing 'pos' (1-based queue position) in body".to_string())
}

fn reorder_from_body(body: &str) -> Result<(usize, usize), String> {
    let v = parse_body(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| "expected JSON object".to_string())?;
    let from = obj
        .get("from")
        .and_then(|x| x.as_i64())
        .ok_or_else(|| "missing integer 'from'".to_string())?;
    let to = obj
        .get("to")
        .and_then(|x| x.as_i64())
        .ok_or_else(|| "missing integer 'to'".to_string())?;
    Ok((from as usize, to as usize))
}

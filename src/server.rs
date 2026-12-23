use crate::crypto_util::{base64_decode, parse_query, percent_decode_path, percent_encode};
use crate::audio_viz::AudioViz;
use crate::chat_router::ChatRouter;
use crate::community::CommunityEngine;
use crate::emotes::EmoteEngine;
use crate::kick_client::{normalize_kick_slug, KickClient};
use crate::media;
use crate::obs_client::OBSClient;
use crate::skins::{
    build_starter_template_zip, delete_custom_skin, ensure_default_skins, import_skin_from_entries,
    import_skin_from_zip, render_widget_html, scan_skins,
};
use crate::state::AppState;
use crate::twitch_eventsub::TwitchEventSubClient;
use crate::twitch_irc::TwitchIRCClient;
use crate::youtube_client::{parse_youtube_video_id, YouTubeClient};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024; // 64 MB for media/skin uploads

const DASHBOARD_HTML: &str = include_str!("../public/index.html");
const THEME_CSS: &str = include_str!("../public/shared/theme.css");
const WS_CLIENT_JS: &str = include_str!("../public/shared/ws-client.js");
const WIDGET_CHAT_HTML: &str = include_str!("../public/widgets/chat.html");
const WIDGET_ALERTS_HTML: &str = include_str!("../public/widgets/alerts.html");
const WIDGET_LAST_FOLLOW_HTML: &str = include_str!("../public/widgets/last-follow.html");
const WIDGET_LAST_SUB_HTML: &str = include_str!("../public/widgets/last-sub.html");
const WIDGET_EMOTE_COMBO_HTML: &str = include_str!("../public/widgets/emote-combo.html");
const WIDGET_MUSIC_HTML: &str = include_str!("../public/widgets/music.html");
const WIDGET_SOUNDBOARD_HTML: &str = include_str!("../public/widgets/soundboard.html");
const WIDGET_CUSTOM_OVERLAY_HTML: &str = include_str!("../public/widgets/custom-overlay.html");
const WIDGET_WHEEL_HTML: &str = include_str!("../public/widgets/wheel.html");
const WIDGET_GIVEAWAY_HTML: &str = include_str!("../public/widgets/giveaway.html");
const WIDGET_CHAT_STATS_HTML: &str = include_str!("../public/widgets/chat-stats.html");
const APP_ICON_ICO: &[u8] = include_bytes!("../assets/app_icon.ico");
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app_icon.png");

const FALLBACK_ARTWORK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 200">
  <rect width="200" height="200" rx="20" fill="#171923"/>
  <circle cx="100" cy="100" r="64" fill="#0d0f17" stroke="#334155" stroke-width="4"/>
  <circle cx="100" cy="100" r="44" fill="none" stroke="#1e293b" stroke-width="2"/>
  <circle cx="100" cy="100" r="22" fill="#7c6cff"/>
  <circle cx="100" cy="100" r="7" fill="#0d0f17"/>
</svg>"##;

pub struct ServerCtx {
    pub state: Arc<AppState>,
    pub emotes: Arc<EmoteEngine>,
    pub audio_viz: Arc<AudioViz>,
    pub community: Arc<CommunityEngine>,
    pub chat_router: Arc<ChatRouter>,
    pub irc: Arc<TwitchIRCClient>,
    pub eventsub: Arc<TwitchEventSubClient>,
    pub kick: Arc<KickClient>,
    pub youtube: Arc<YouTubeClient>,
    pub obs: Arc<OBSClient>,
}

pub fn bind_and_spawn_server(ctx: Arc<ServerCtx>, preferred_port: u16) -> Result<u16, String> {
    let mut listener_opt = None;
    let mut chosen_port = preferred_port;

    for offset in 0..=20u16 {
        let candidate = preferred_port.saturating_add(offset);
        if candidate == 0 {
            continue;
        }
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", candidate)) {
            chosen_port = candidate;
            listener_opt = Some(listener);
            break;
        }
    }

    let listener = listener_opt.ok_or_else(|| {
        format!(
            "No se pudo abrir ningún puerto local entre {preferred_port} y {}",
            preferred_port.saturating_add(20)
        )
    })?;

    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Error configurando socket no bloqueante: {e}"))?;

    ctx.state.set_bound_port(chosen_port);

    thread::Builder::new()
        .name("companion-http".to_string())
        .spawn(move || {
            accept_loop(listener, ctx);
        })
        .map_err(|e| format!("No se pudo iniciar hilo HTTP: {e}"))?;

    Ok(chosen_port)
}

fn accept_loop(listener: TcpListener, ctx: Arc<ServerCtx>) {
    while !ctx.state.is_shutdown() {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let c = Arc::clone(&ctx);
                let _ = thread::Builder::new()
                    .name("http-worker".to_string())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
                        handle_connection(stream, c);
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(35));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(80));
            }
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, String> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut request_line = String::new();
    let n = reader
        .read_line(&mut request_line)
        .map_err(|e| format!("Read error: {e}"))?;
    if n == 0 {
        return Err("Empty connection".to_string());
    }

    let parts: Vec<&str> = request_line.trim_end().split_whitespace().collect();
    if parts.len() < 2 {
        return Err("Malformed request line".to_string());
    }
    let method = parts[0].to_ascii_uppercase();
    let target = parts[1];

    let (raw_path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    let path = percent_decode_path(raw_path);
    let query = parse_query(raw_query);

    let mut headers = HashMap::new();
    let mut content_length: usize = 0;
    let mut header_bytes = request_line.len();

    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("Header read error: {e}"))?;
        if n == 0 {
            break;
        }
        header_bytes += n;
        if header_bytes > MAX_HEADER_BYTES {
            return Err("Headers too large".to_string());
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let v = val.trim().to_string();
            if key == "content-length" {
                content_length = v.parse::<usize>().unwrap_or(0);
            }
            headers.insert(key, v);
        }
    }

    if content_length > MAX_BODY_BYTES {
        return Err("El archivo supera el tamaño máximo permitido (64MB).".to_string());
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("Body read error: {e}"))?;
    }

    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn handle_connection(mut stream: TcpStream, ctx: Arc<ServerCtx>) {
    let req = match read_http_request(&mut stream) {
        Ok(r) => r,
        Err(_) => return,
    };

    if req.method == "OPTIONS" {
        let _ = send_response(
            &mut stream,
            204,
            "No Content",
            "text/plain",
            b"",
            &[("Access-Control-Allow-Methods", "GET, POST, DELETE, OPTIONS")],
        );
        return;
    }

    // WebSocket Upgrade for local Companion Bus (/ws)
    if req
        .headers
        .get("upgrade")
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
    {
        if let Some(sec_key) = req.headers.get("sec-websocket-key") {
            let init_payload = json!({
                "state": ctx.state.sanitized_companion_state(),
                "status": ctx.state.status_snapshot(),
                "nowbar": ctx.state.public_payload(),
                "community": ctx.community.snapshot(),
                "recentChat": ctx.state.recent_chat_snapshot()
            });
            ctx.state.ws_hub.accept_client(stream, sec_key, init_payload);
        }
        return;
    }

    // NowBar SSE stream
    if req.method == "GET" && req.path == "/api/events" {
        handle_sse(stream, Arc::clone(&ctx.state));
        return;
    }

    // Real-time audio spectrum & waveform SSE stream (WASAPI Loopback)
    if req.method == "GET" && req.path == "/api/audio-stream" {
        handle_audio_sse(stream, Arc::clone(&ctx.state), Arc::clone(&ctx.audio_viz));
        return;
    }

    // Media File Streaming with Range support
    if req.method == "GET" && req.path == "/media-file" {
        let target_path = req.query.get("path").map(|s| s.as_str()).unwrap_or("");
        let range = req.headers.get("range").map(|s| s.as_str());
        media::stream_media_file(&mut stream, &ctx.state, target_path, range);
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        // ==================== STATIC EMBEDDED UI & WIDGETS ====================
        ("GET", "/") | ("GET", "/index.html") => {
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                DASHBOARD_HTML.as_bytes(),
                &[("Cache-Control", "no-store")],
            );
        }
        ("GET", "/favicon.ico") => {
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "image/x-icon",
                APP_ICON_ICO,
                &[("Cache-Control", "public, max-age=86400")],
            );
        }
        ("GET", "/assets/app_icon.png") | ("GET", "/app_icon.png") => {
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "image/png",
                APP_ICON_PNG,
                &[("Cache-Control", "public, max-age=86400")],
            );
        }
        ("GET", "/shared/theme.css") => {
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "text/css; charset=utf-8",
                THEME_CSS.as_bytes(),
                &[("Cache-Control", "no-cache")],
            );
        }
        ("GET", "/shared/ws-client.js") => {
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "application/javascript; charset=utf-8",
                WS_CLIENT_JS.as_bytes(),
                &[("Cache-Control", "no-cache")],
            );
        }
        ("GET", "/widgets/chat.html") | ("GET", "/widgets/chat") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_CHAT_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/alerts.html") | ("GET", "/widgets/alerts") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_ALERTS_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/last-follow.html") | ("GET", "/widgets/last-follow") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_LAST_FOLLOW_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/last-sub.html") | ("GET", "/widgets/last-sub") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_LAST_SUB_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/emote-combo.html") | ("GET", "/widgets/emote-combo") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_EMOTE_COMBO_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/music.html") | ("GET", "/widgets/music") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_MUSIC_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/soundboard.html") | ("GET", "/widgets/soundboard") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_SOUNDBOARD_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/custom-overlay.html") | ("GET", "/widgets/custom-overlay") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_CUSTOM_OVERLAY_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/wheel.html") | ("GET", "/widgets/wheel") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_WHEEL_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/giveaway.html") | ("GET", "/widgets/giveaway") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_GIVEAWAY_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }
        ("GET", "/widgets/chat-stats.html") | ("GET", "/widgets/chat-stats") => {
            let _ = send_response(&mut stream, 200, "OK", "text/html; charset=utf-8", WIDGET_CHAT_STATS_HTML.as_bytes(), &[("Cache-Control", "no-cache")]);
        }

        // ==================== NOWBAR MODULAR WIDGET & SKINS ====================
        ("GET", "/widget") | ("GET", "/widgets/nowbar") | ("GET", "/widgets/nowbar.html") => {
            let skin_id = req
                .query
                .get("skin")
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| ctx.state.config_snapshot().active_skin);

            let html_res = render_widget_html(&ctx.state.skins_dir, &skin_id).or_else(|_| {
                let first = ctx
                    .state
                    .skins_snapshot()
                    .first()
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| "retrowave".to_string());
                render_widget_html(&ctx.state.skins_dir, &first)
            });

            match html_res {
                Ok(html) => {
                    let _ = send_response(
                        &mut stream,
                        200,
                        "OK",
                        "text/html; charset=utf-8",
                        html.as_bytes(),
                        &[("Cache-Control", "no-store")],
                    );
                }
                Err(err) => {
                    let _ = send_json_error(&mut stream, 404, &err);
                }
            }
        }
        ("GET", p) if p.starts_with("/skins/") => {
            serve_skin_static(&mut stream, &ctx.state.skins_dir, &p["/skins/".len()..]);
        }
        ("GET", "/api/health") => {
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }
        ("GET", "/api/tts") => {
            let raw_lang = req.query.get("lang").map(|s| s.as_str()).unwrap_or("es-MX");
            let lang = match raw_lang {
                "es-MX" | "es-ES" | "es-US" | "en-US" | "en-GB" | "pt-BR" | "ja" | "fr"
                | "it" | "de" | "ko" => raw_lang,
                _ => "es-MX",
            };
            let raw_text = req.query.get("text").map(|s| s.as_str()).unwrap_or("Hola comunidad");
            let clean_text: String = raw_text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
            let q = if clean_text.is_empty() { "Hola".to_string() } else { clean_text };
            let url = format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&client=tw-ob&tl={}&q={}",
                percent_encode(lang),
                percent_encode(&q)
            );
            match crate::winhttp_client::http_request(
                "GET",
                &url,
                &[("User-Agent", "Mozilla/5.0")],
                None,
                8_000,
            ) {
                Ok(resp) if resp.status >= 200 && resp.status < 300 && !resp.body.is_empty() => {
                    let _ = send_response(
                        &mut stream,
                        200,
                        "OK",
                        "audio/mpeg",
                        &resp.body,
                        &[("Cache-Control", "public, max-age=300")],
                    );
                }
                _ => {
                    let _ = send_json_error(
                        &mut stream,
                        503,
                        "No se pudo generar voz online (usando voz local)",
                    );
                }
            }
        }
        ("GET", "/api/artwork") => {
            if let Some(art) = ctx.state.current_artwork() {
                let _ = send_response(
                    &mut stream,
                    200,
                    "OK",
                    &art.mime,
                    &art.bytes,
                    &[("Cache-Control", "public, max-age=300")],
                );
            } else {
                let _ = send_response(
                    &mut stream,
                    200,
                    "OK",
                    "image/svg+xml",
                    FALLBACK_ARTWORK_SVG,
                    &[("Cache-Control", "no-store")],
                );
            }
        }
        ("POST", "/api/config") => handle_update_music_config(&mut stream, &ctx.state, &req.body),
        ("POST", "/api/demo") => handle_demo(&mut stream, &ctx.state, &req.body),
        ("GET", "/api/skins") => {
            let skins = ctx.state.skins_snapshot();
            let _ = send_json(&mut stream, 200, &skins);
        }
        ("POST", "/api/skins/reload") => {
            let skins = scan_skins(&ctx.state.skins_dir);
            ctx.state.set_skins(skins.clone(), true);
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "skins": skins }));
        }
        ("POST", "/api/skins/import-zip") => {
            match import_skin_from_zip(&ctx.state.skins_dir, &req.body) {
                Ok(manifest) => {
                    let skins = scan_skins(&ctx.state.skins_dir);
                    let activate = req
                        .query
                        .get("activate")
                        .map(|v| v != "0" && v != "false")
                        .unwrap_or(true);
                    if activate {
                        let _ = ctx.state.set_active_skin(&manifest.id);
                    }
                    ctx.state.set_skins(skins.clone(), true);
                    let _ = send_json(
                        &mut stream,
                        200,
                        &json!({ "ok": true, "skin": manifest, "skins": skins }),
                    );
                }
                Err(err) => {
                    let _ = send_json_error(&mut stream, 400, &err);
                }
            }
        }
        ("POST", "/api/skins/import-files") => {
            handle_import_files(&mut stream, &ctx.state, &req.body);
        }
        ("DELETE", p) if p.starts_with("/api/skins/") => {
            let id = p["/api/skins/".len()..].trim_matches('/');
            match delete_custom_skin(&ctx.state.skins_dir, id) {
                Ok(()) => {
                    let skins = scan_skins(&ctx.state.skins_dir);
                    ctx.state.set_skins(skins.clone(), true);
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "skins": skins }));
                }
                Err(err) => {
                    let _ = send_json_error(&mut stream, 400, &err);
                }
            }
        }
        ("GET", "/api/skins/template.zip") => {
            let zip_bytes = build_starter_template_zip();
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "application/zip",
                &zip_bytes,
                &[(
                    "Content-Disposition",
                    "attachment; filename=\"nowbar-skin-template.zip\"",
                )],
            );
        }
        ("POST", "/api/skins/restore-defaults") => {
            if let Err(err) = ensure_default_skins(&ctx.state.skins_dir, true) {
                let _ = send_json_error(&mut stream, 500, &err);
                return;
            }
            let skins = scan_skins(&ctx.state.skins_dir);
            ctx.state.set_skins(skins.clone(), true);
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "skins": skins }));
        }
        ("POST", "/api/open-skins-folder") => {
            let target = ctx.state.skins_dir.to_string_lossy().to_string();
            crate::tray::open_url_or_path(&target);
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        ("GET", "/api/audio") => {
            ctx.audio_viz.mark_http_poll();
            let frame = ctx.audio_viz.latest_frame();
            let _ = send_json(&mut stream, 200, &frame);
        }

        // ==================== UNIFIED STATE & MEDIA API ====================
        ("GET", "/api/state") => {
            let nb = serde_json::to_value(ctx.state.public_payload()).unwrap_or_else(|_| json!({}));
            let mut merged = nb.as_object().cloned().unwrap_or_default();
            merged.insert("state".to_string(), ctx.state.sanitized_companion_state());
            merged.insert("status".to_string(), ctx.state.status_snapshot());
            merged.insert("community".to_string(), ctx.community.snapshot());
            merged.insert(
                "mediaFiles".to_string(),
                serde_json::to_value(media::scan_all(&ctx.state)).unwrap_or_else(|_| json!([])),
            );
            let _ = send_json(&mut stream, 200, &Value::Object(merged));
        }

        ("GET", "/api/media/list") => {
            let folders: Vec<String> = media::get_configured_folders(&ctx.state)
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            let active = media::get_active_folder(&ctx.state)
                .to_string_lossy()
                .to_string();
            let _ = send_json(
                &mut stream,
                200,
                &json!({
                    "ok": true,
                    "activeFolder": active,
                    "customFolders": folders,
                    "files": media::scan_all(&ctx.state)
                }),
            );
        }

        ("POST", "/api/media/folders") => {
            let body: Value = parse_body_json(&req.body);
            let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("add");
            let folder_path = body.get("folderPath").and_then(|v| v.as_str()).unwrap_or("");
            let res = if action == "remove" {
                media::remove_folder(&ctx.state, folder_path)
            } else {
                let active = body.get("setAsActive").and_then(|v| v.as_bool()).unwrap_or(true);
                media::add_folder(&ctx.state, folder_path, active)
            };
            match res {
                Ok(mut val) => {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("ok".to_string(), Value::Bool(true));
                    }
                    let _ = send_json(&mut stream, 200, &val);
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/media/browse-folder") => {
            if let Some(chosen) = media::open_windows_folder_picker() {
                match media::add_folder(&ctx.state, &chosen, true) {
                    Ok(mut val) => {
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("ok".to_string(), Value::Bool(true));
                            obj.insert("chosen".to_string(), Value::String(chosen));
                        }
                        let _ = send_json(&mut stream, 200, &val);
                    }
                    Err(e) => {
                        let _ = send_json_error(&mut stream, 400, &e);
                    }
                }
            } else {
                let _ = send_json(&mut stream, 200, &json!({ "ok": false, "cancelled": true }));
            }
        }

        ("POST", "/api/media/upload") => {
            let body: Value = parse_body_json(&req.body);
            let file_name = body.get("fileName").and_then(|v| v.as_str()).unwrap_or("");
            let b64 = body.get("base64Data").and_then(|v| v.as_str()).unwrap_or("");
            let target_folder = body.get("targetFolder").and_then(|v| v.as_str());
            match media::save_uploaded_file(&ctx.state, file_name, b64, target_folder) {
                Ok(saved) => {
                    let _ = send_json(
                        &mut stream,
                        200,
                        &json!({
                            "ok": true,
                            "file": saved,
                            "files": media::scan_all(&ctx.state)
                        }),
                    );
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        // ==================== COMPANION STATE & OVERLAY API ====================
        ("POST", "/api/state/update") => {
            let body: Value = parse_body_json(&req.body);
            let prev_channel = ctx
                .state
                .companion_snapshot()
                .get("channel")
                .and_then(|v| v.as_str())
                .unwrap_or("comfygamers")
                .to_string();

            let updated_state = ctx.state.update_companion(&body);

            if let Some(ch) = body.get("channel").and_then(|v| v.as_str()) {
                if ch != prev_channel {
                    ctx.irc.reconnect();
                }
            }
            let labels = ctx.state.labels_payload();
            ctx.state.ws_hub.broadcast("label:update", labels);

            if let Some(np) = body.get("nowPlaying") {
                ctx.state.ws_hub.broadcast("music:update", np.clone());
            }
            if body.get("alertsConfig").is_some() || body.get("chatConfig").is_some() {
                let mut cfg_patch = Map::new();
                if let Some(ac) = body.get("alertsConfig") {
                    cfg_patch.insert("alertsConfig".to_string(), ac.clone());
                }
                if let Some(cc) = body.get("chatConfig") {
                    cfg_patch.insert("chatConfig".to_string(), cc.clone());
                }
                ctx.state
                    .ws_hub
                    .broadcast("config:update", Value::Object(cfg_patch));
            }
            if let Some(ap) = body.get("alertProfiles") {
                ctx.state.ws_hub.broadcast("profiles:update", ap.clone());
            }
            if let Some(oc) = body.get("overlayConfig") {
                ctx.state.ws_hub.broadcast("overlay:update", oc.clone());
            }
            if let Some(use_nb) = body
                .get("nowbarConfig")
                .and_then(|n| n.get("useNowBarWidgetInObs"))
                .and_then(|v| v.as_bool())
            {
                let _ = ctx.state.update_config(|cfg, _| {
                    cfg.use_nowbar_widget_in_obs = use_nb;
                });
            }

            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "state": updated_state }));
        }

        ("POST", "/api/alerts/profiles") => {
            let body: Value = parse_body_json(&req.body);
            let profiles = body.get("alertProfiles").cloned().unwrap_or(body);
            let updated = ctx
                .state
                .update_companion(&json!({ "alertProfiles": profiles }));
            let ap = updated.get("alertProfiles").cloned().unwrap_or(json!({}));
            ctx.state.ws_hub.broadcast("profiles:update", ap.clone());
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "alertProfiles": ap }));
        }

        ("POST", "/api/overlay/config") => {
            let body: Value = parse_body_json(&req.body);
            let ov = body.get("overlayConfig").cloned().unwrap_or(body);
            let updated = ctx
                .state
                .update_companion(&json!({ "overlayConfig": ov }));
            let oc = updated.get("overlayConfig").cloned().unwrap_or(json!({}));
            ctx.state.ws_hub.broadcast("overlay:update", oc.clone());
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "overlayConfig": oc }));
        }

        // ==================== SOUNDBOARD API ====================
        ("POST", "/api/soundboard/save") => {
            let body: Value = parse_body_json(&req.body);
            let updated = ctx
                .state
                .update_companion(&json!({ "soundboard": body }));
            let sb = updated.get("soundboard").cloned().unwrap_or(json!({}));
            ctx.state.ws_hub.broadcast("soundboard:config", sb.clone());
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "soundboard": sb }));
        }

        ("POST", "/api/soundboard/trigger") => {
            let body: Value = parse_body_json(&req.body);
            let item_opt = if let Some(it) = body.get("item") {
                Some(it.clone())
            } else if let Some(id) = body.get("id").and_then(|v| v.as_str()) {
                ctx.state
                    .companion_snapshot()
                    .get("soundboard")
                    .and_then(|s| s.get("items"))
                    .and_then(|arr| arr.as_array())
                    .and_then(|arr| {
                        arr.iter()
                            .find(|x| x.get("id").and_then(|v| v.as_str()) == Some(id))
                            .cloned()
                    })
            } else {
                None
            };

            match item_opt {
                Some(item) => {
                    let triggered_by = body
                        .get("triggeredBy")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Streamer (Panel)");
                    let triggered = ctx
                        .state
                        .dispatch_soundboard(&item, triggered_by, "dashboard");
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "triggered": triggered }));
                }
                None => {
                    let _ = send_json_error(&mut stream, 400, "Sonido de Soundboard no encontrado");
                }
            }
        }

        ("POST", "/api/soundboard/stop") => {
            ctx.state.ws_hub.broadcast("soundboard:stop", json!({}));
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        // ==================== COMMUNITY, GAMES & STATS API ====================
        ("GET", "/api/community/state") => {
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": ctx.community.snapshot() }));
        }

        ("POST", "/api/community/config") => {
            let body: Value = parse_body_json(&req.body);
            let section = body.get("section").and_then(|v| v.as_str()).unwrap_or("");
            let cfg_patch = body.get("config").cloned().unwrap_or_else(|| json!({}));
            match ctx.community.update_config(section, cfg_patch) {
                Ok(snap) => { let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap })); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/community/wheel/spin") => {
            let body: Value = parse_body_json(&req.body);
            let triggered_by = body.get("triggeredBy").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or("Streamer (Panel)");
            match ctx.community.spin_wheel(triggered_by, "dashboard") {
                Ok((payload, chat_reply)) => {
                    if let Some(msg) = chat_reply {
                        ctx.chat_router.broadcast_bot_reply(None, &msg);
                    }
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "spin": payload, "community": ctx.community.snapshot() }));
                }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/community/giveaway/action") => {
            let body: Value = parse_body_json(&req.body);
            let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("");
            match action {
                "open" => {
                    let snap = ctx.community.set_giveaway_open(true);
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap }));
                }
                "close" => {
                    let snap = ctx.community.set_giveaway_open(false);
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap }));
                }
                "clear" => {
                    let snap = ctx.community.clear_giveaway();
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap }));
                }
                "add" => {
                    let name = body.get("displayName").or_else(|| body.get("username")).and_then(|v| v.as_str()).unwrap_or("");
                    let is_sub = body.get("isSub").and_then(|v| v.as_bool()).unwrap_or(false);
                    let is_vip = body.get("isVip").and_then(|v| v.as_bool()).unwrap_or(false);
                    let snap = ctx.community.add_giveaway_entry_manual(name, is_sub, is_vip);
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap }));
                }
                "remove" => {
                    let u = body.get("username").and_then(|v| v.as_str()).unwrap_or("");
                    let snap = ctx.community.remove_giveaway_entry(u);
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap }));
                }
                "import_chat" => {
                    let (snap, added) = ctx.community.import_active_chatters();
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "added": added, "community": snap }));
                }
                "import_twitch" => {
                    match ctx.eventsub.fetch_channel_chatters() {
                        Ok(list) => {
                            let (snap, added) = ctx.community.import_external_chatters(&list);
                            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "added": added, "community": snap }));
                        }
                        Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
                    }
                }
                "draw" | "reroll" => {
                    let reroll = action == "reroll";
                    match ctx.community.draw_giveaway_winner(reroll) {
                        Ok((payload, chat_reply)) => {
                            if let Some(msg) = chat_reply {
                                ctx.chat_router.broadcast_bot_reply(None, &msg);
                            }
                            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "draw": payload, "community": ctx.community.snapshot() }));
                        }
                        Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
                    }
                }
                _ => { let _ = send_json_error(&mut stream, 400, "Acción de sorteo inválida"); }
            }
        }

        ("POST", "/api/community/points") => {
            let body: Value = parse_body_json(&req.body);
            let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("add");
            if action == "reset_all" {
                let snap = ctx.community.reset_all_points();
                let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap }));
            } else {
                let u = body.get("username").and_then(|v| v.as_str()).unwrap_or("");
                let amount = body.get("amount").and_then(|v| v.as_i64()).unwrap_or(0);
                let set_exact = action == "set";
                match ctx.community.adjust_points(u, amount, set_exact) {
                    Ok(snap) => { let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap })); }
                    Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
                }
            }
        }

        ("POST", "/api/community/stats/action") => {
            let body: Value = parse_body_json(&req.body);
            let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let snap = match action {
                "keyword_delta" => {
                    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let delta = body.get("delta").and_then(|v| v.as_i64()).unwrap_or(1);
                    ctx.community.adjust_keyword(id, delta, false)
                }
                "keyword_reset" => {
                    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    ctx.community.adjust_keyword(id, 0, true)
                }
                "reset_session" => ctx.community.reset_session_stats(),
                _ => {
                    let _ = send_json_error(&mut stream, 400, "Acción de estadísticas inválida");
                    return;
                }
            };
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "community": snap }));
        }

        // ==================== ALERTS, CHAT & COMBO TESTS ====================
        ("POST", "/api/alerts/trigger") => {
            let body: Value = parse_body_json(&req.body);
            let update_st = body
                .get("updateState")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let entry = ctx.state.dispatch_alert(body, update_st);
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "event": entry }));
        }

        ("POST", "/api/alerts/replay") => {
            let body: Value = parse_body_json(&req.body);
            let entry = ctx.state.dispatch_alert(body, false);
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "event": entry }));
        }

        ("POST", "/api/alerts/skip") => {
            ctx.state.ws_hub.broadcast("alert:skip", json!({}));
            ctx.state.ws_hub.broadcast("soundboard:stop", json!({}));
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        ("POST", "/api/chat/test") => {
            let body: Value = parse_body_json(&req.body);
            let platform = body
                .get("platform")
                .and_then(|v| v.as_str())
                .unwrap_or("twitch");
            let display_name = body
                .get("displayName")
                .and_then(|v| v.as_str())
                .unwrap_or("SynthGamer99");
            let text = body
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("¡Qué tremendo quedó este overlay nuevo! PogChamp catJAM KEKW");
            let color = body
                .get("color")
                .and_then(|v| v.as_str())
                .unwrap_or("#ff2a85");
            let badges = body.get("badges").cloned().unwrap_or(Value::Null);
            let msg = ctx
                .chat_router
                .inject_local_message(platform, display_name, text, color, badges, true);
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "message": msg }));
        }

        ("POST", "/api/combo/test") => {
            let body: Value = parse_body_json(&req.body);
            let emote_name = body
                .get("emoteName")
                .and_then(|v| v.as_str())
                .unwrap_or("catJAM");
            let count = body.get("count").and_then(|v| v.as_u64()).unwrap_or(7);
            let em = ctx.emotes.get_emote(emote_name).unwrap_or_else(|| {
                crate::emotes::EmoteDef {
                    name: emote_name.to_string(),
                    provider: "7tv".to_string(),
                    url: "https://cdn.betterttv.net/emote/5f1b0186cf6d2144653d2970/2x.webp".to_string(),
                }
            });
            ctx.state.ws_hub.broadcast(
                "emote:burst",
                json!({
                    "emoteName": em.name,
                    "emoteUrl": em.url,
                    "provider": em.provider,
                    "amount": 10,
                    "comboCount": count
                }),
            );
            let tier = if count >= 15 {
                "GODLIKE SYNTH"
            } else if count >= 8 {
                "ULTRA NEON"
            } else {
                "SUPER COMBO"
            };
            ctx.state.ws_hub.broadcast(
                "emote:combo",
                json!({
                    "emoteName": em.name,
                    "emoteUrl": em.url,
                    "provider": em.provider,
                    "count": count,
                    "tier": tier
                }),
            );
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        // ==================== OBS WEBSOCKET ROUTES ====================
        ("POST", "/api/obs/apply") => {
            let body: Value = parse_body_json(&req.body);
            let include_music = body
                .get("includeMusic")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let use_nowbar = match body.get("musicMode").and_then(|v| v.as_str()) {
                Some("companion") => false,
                Some("nowbar") => true,
                _ => ctx.state.config_snapshot().use_nowbar_widget_in_obs,
            };
            let base_url = format!("http://127.0.0.1:{}", ctx.state.bound_port());
            match ctx
                .obs
                .apply_companion_sources(&base_url, include_music, use_nowbar)
            {
                Ok(mut val) => {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("ok".to_string(), Value::Bool(true));
                    }
                    let _ = send_json(&mut stream, 200, &val);
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/obs/restore") => match ctx.obs.restore_backup_sources() {
            Ok(mut val) => {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("ok".to_string(), Value::Bool(true));
                }
                let _ = send_json(&mut stream, 200, &val);
            }
            Err(e) => {
                let _ = send_json_error(&mut stream, 400, &e);
            }
        },

        ("POST", "/api/obs/scene") => {
            let body: Value = parse_body_json(&req.body);
            let scene_name = body.get("sceneName").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.obs.set_scene(scene_name) {
                Ok(mut val) => {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("ok".to_string(), Value::Bool(true));
                    }
                    let _ = send_json(&mut stream, 200, &val);
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/obs/config") => {
            let body: Value = parse_body_json(&req.body);
            let mut obs_patch = serde_json::Map::new();
            if let Some(h) = body.get("host").and_then(|v| v.as_str()) {
                let t = h.trim();
                if !t.is_empty() {
                    obs_patch.insert("host".to_string(), Value::String(t.to_string()));
                }
            }
            if let Some(p) = body.get("port").and_then(|v| v.as_u64()) {
                if p > 0 && p <= 65535 {
                    obs_patch.insert("port".to_string(), Value::from(p));
                }
            }
            let clear_pw = body.get("clearPassword").and_then(|v| v.as_bool()).unwrap_or(false);
            if clear_pw {
                obs_patch.insert("password".to_string(), Value::String(String::new()));
            } else if let Some(pw) = body.get("password").and_then(|v| v.as_str()) {
                if !pw.is_empty() && pw != "***configured***" {
                    obs_patch.insert("password".to_string(), Value::String(pw.to_string()));
                }
            }
            if !obs_patch.is_empty() {
                ctx.state.update_companion(&json!({ "obsConfig": Value::Object(obs_patch) }));
            }
            ctx.obs.reconnect();
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        // ==================== TWITCH AUTH & CONTROL ROUTES ====================
        ("POST", "/api/window/focus") => {
            let focused = crate::tray::focus_existing_window();
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "focused": focused }));
        }

        ("GET", "/auth/twitch/callback") => {
            const CALLBACK_HTML: &str = r##"<!DOCTYPE html>
<html lang="es">
<head>
  <meta charset="UTF-8" />
  <title>Conectando con Twitch...</title>
  <style>
    body { margin:0; font-family:'Segoe UI',sans-serif; background:#141625; color:#f4f4f8; display:flex; align-items:center; justify-content:center; height:100vh; }
    .box { background:#1e2238; border:2px solid #9146ff; border-radius:16px; padding:28px 34px; max-width:440px; text-align:center; box-shadow:0 14px 40px rgba(0,0,0,0.5); }
    h2 { margin:0 0 10px; font-size:20px; }
    p { margin:0; font-size:14px; color:#b8c4d8; line-height:1.5; }
    .back-link { display:inline-block; margin-top:16px; padding:7px 14px; border-radius:8px; border:1px solid #5a6988; color:#d8e2f0; text-decoration:none; font-size:12px; }
    .back-link:hover { background:#2a3050; }
  </style>
</head>
<body>
  <div class="box">
    <h2 id="st-title">🔄 Procesando autorización de Twitch...</h2>
    <p id="st-desc">Validando token y conectando EventSub + Chat...</p>
    <a id="open-web-link" class="back-link" href="/" style="display:none;">Abrir panel en navegador</a>
  </div>
  <script>
    (async function() {
      const titleEl = document.getElementById('st-title');
      const descEl = document.getElementById('st-desc');
      const linkEl = document.getElementById('open-web-link');
      const hash = new URLSearchParams(window.location.hash.replace(/^#/, ''));
      const query = new URLSearchParams(window.location.search);
      const token = hash.get('access_token');
      const err = query.get('error_description') || query.get('error') || hash.get('error_description');
      if (!token) {
        titleEl.textContent = '❌ No se recibió el token de Twitch';
        descEl.textContent = err || 'Autorización cancelada o incompleta.';
        return;
      }
      try {
        const res = await fetch('/api/twitch/token', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ accessToken: token })
        });
        const data = await res.json();
        if (!res.ok) throw new Error(data.error || 'Token inválido');
        const login = data.user && data.user.login ? data.user.login : 'tu canal';
        titleEl.textContent = '✅ Cuenta @' + login + ' conectada';
        if (window.opener && !window.opener.closed) {
          try { window.opener.postMessage({ type: 'twitch-auth-ok', login }, '*'); } catch {}
          descEl.textContent = 'EventSub y Chat listos. Esta ventana se cerrará automáticamente...';
          setTimeout(() => { window.close(); }, 900);
        } else {
          fetch('/api/window/focus', { method: 'POST' }).catch(() => {});
          descEl.textContent = 'Conectado correctamente. Ya podés cerrar esta pestaña y volver a Comfy Companion Plus.';
          linkEl.style.display = 'inline-block';
        }
      } catch (e) {
        titleEl.textContent = '❌ Error conectando cuenta';
        descEl.textContent = e.message;
      }
    })();
  </script>
</body>
</html>"##;
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                CALLBACK_HTML.as_bytes(),
                &[("Cache-Control", "no-store")],
            );
        }

        ("POST", "/api/twitch/quick-link") => {
            let res = ctx.eventsub.create_quick_token_link();
            let _ = send_json(&mut stream, 200, &res);
        }

        ("POST", "/api/twitch/disconnect") => {
            ctx.eventsub.disconnect();
            ctx.irc.reconnect();
            let st = ctx.state.status_snapshot();
            ctx.state.ws_hub.broadcast("status:update", st);
            ctx.state.ws_hub.broadcast(
                "auth:update",
                json!({ "platform": "twitch", "connected": false, "label": "" }),
            );
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        ("POST", "/api/twitch/device") => {
            let body: Value = parse_body_json(&req.body);
            let client_id = body.get("clientId").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.eventsub.start_device_flow(client_id) {
                Ok(mut val) => {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("ok".to_string(), Value::Bool(true));
                    }
                    let _ = send_json(&mut stream, 200, &val);
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/twitch/token") => {
            let body: Value = parse_body_json(&req.body);
            let client_id = body.get("clientId").and_then(|v| v.as_str()).unwrap_or("");
            let access_token = body
                .get("accessToken")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match ctx.eventsub.save_and_connect_token(client_id, access_token) {
                Ok(user) => {
                    ctx.irc.reconnect();
                    let label = user
                        .get("login")
                        .and_then(|v| v.as_str())
                        .map(|s| format!("@{s}"))
                        .unwrap_or_default();
                    let st = ctx.state.status_snapshot();
                    ctx.state.ws_hub.broadcast("status:update", st);
                    ctx.state.ws_hub.broadcast(
                        "auth:update",
                        json!({ "platform": "twitch", "connected": true, "label": label }),
                    );
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "user": user }));
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("GET", "/api/twitch/channel") => {
            match ctx.eventsub.get_channel_info() {
                Ok(val) => {
                    let _ = send_json(&mut stream, 200, &val);
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("GET", "/api/twitch/categories") => {
            let q = req.query.get("q").map(|s| s.as_str()).unwrap_or("");
            match ctx.eventsub.search_categories(q) {
                Ok(val) => {
                    let _ = send_json(&mut stream, 200, &val);
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/twitch/channel") => {
            let body: Value = parse_body_json(&req.body);
            match ctx.eventsub.update_channel_info(&body) {
                Ok(val) => {
                    let _ = send_json(&mut stream, 200, &val);
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/twitch/chat/send") => {
            let body: Value = parse_body_json(&req.body);
            let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.irc.send_chat_message(msg) {
                Ok(_) => {
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "via": "irc" }));
                }
                Err(irc_err) => {
                    if irc_err.contains("reconectando") {
                        match ctx.eventsub.send_helix_chat_message(msg) {
                            Ok(_) => {
                                let comp = ctx.state.companion_snapshot();
                                let login = comp
                                    .get("twitchAuth")
                                    .and_then(|a| a.get("login"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("comfygamers");
                                let badges = json!([{ "type": "broadcaster", "label": "STREAMER", "icon": "👑" }]);
                                let _ = ctx.irc.inject_chat_message(login, msg, "#ff2a85", badges);
                                let _ = send_json(&mut stream, 200, &json!({ "ok": true, "via": "helix" }));
                            }
                            Err(e) => {
                                let _ = send_json_error(&mut stream, 400, &e);
                            }
                        }
                    } else {
                        let _ = send_json_error(&mut stream, 400, &irc_err);
                    }
                }
            }
        }

        ("POST", "/api/twitch/announcement") => {
            let body: Value = parse_body_json(&req.body);
            let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
            let color = body.get("color").and_then(|v| v.as_str()).unwrap_or("primary");
            match ctx.eventsub.send_announcement(msg, color) {
                Ok(_) => {
                    let comp = ctx.state.companion_snapshot();
                    let login = comp
                        .get("twitchAuth")
                        .and_then(|a| a.get("login"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("comfygamers");
                    let badges = json!([{ "type": "broadcaster", "label": "ANUNCIO", "icon": "📢" }]);
                    let _ = ctx.irc.inject_chat_message(login, msg, "#ffb800", badges);
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/twitch/chat/settings") => {
            let body: Value = parse_body_json(&req.body);
            match ctx.eventsub.update_chat_settings(&body) {
                Ok(val) => {
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "chatSettings": val }));
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/twitch/chat/clear") => {
            match ctx.eventsub.clear_chat() {
                Ok(_) => {
                    ctx.state.clear_recent_chat_scoped(Some("twitch"), None);
                    ctx.state
                        .ws_hub
                        .broadcast("chat:clear", json!({ "platform": "twitch" }));
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/twitch/config") => {
            let body: Value = parse_body_json(&req.body);
            let mut root_patch = Map::new();
            let mut enabled_changed = None;
            if let Some(en) = body.get("enabled").and_then(|v| v.as_bool()) {
                root_patch.insert("twitchConfig".to_string(), json!({ "enabled": en }));
                enabled_changed = Some(en);
            }
            if let Some(ch) = body.get("channel").and_then(|v| v.as_str()) {
                let clean = ch.trim().trim_start_matches('#').to_ascii_lowercase();
                if !clean.is_empty() {
                    root_patch.insert("channel".to_string(), Value::String(clean));
                }
            }
            let updated = if !root_patch.is_empty() {
                ctx.state.update_companion(&Value::Object(root_patch))
            } else {
                ctx.state.sanitized_companion_state()
            };
            if let Some(en) = enabled_changed {
                if en {
                    ctx.eventsub.spawn_if_configured();
                } else {
                    ctx.eventsub.stop_session();
                }
            }
            ctx.irc.reconnect();
            let st = ctx.state.status_snapshot();
            ctx.state.ws_hub.broadcast("status:update", st.clone());
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "state": updated, "status": st }));
        }

        ("POST", "/api/twitch/shoutout") => {
            let body: Value = parse_body_json(&req.body);
            let target = body.get("target").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.eventsub.send_shoutout(target) {
                Ok(_) => {
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        ("POST", "/api/twitch/marker") => {
            let body: Value = parse_body_json(&req.body);
            let desc = body.get("description").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.eventsub.create_stream_marker(desc) {
                Ok(val) => {
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "marker": val }));
                }
                Err(e) => {
                    let _ = send_json_error(&mut stream, 400, &e);
                }
            }
        }

        // ==================== UNIFIED MULTIPLATFORM ROUTES ====================
        ("POST", "/api/chat/send") => {
            let body: Value = parse_body_json(&req.body);
            let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("").trim();
            if msg.is_empty() {
                let _ = send_json_error(&mut stream, 400, "El mensaje está vacío.");
                return;
            }
            let targets = extract_targets(&body);
            let res = ctx.chat_router.send_to_targets(&targets, msg);
            let _ = send_json(&mut stream, 200, &res);
        }

        ("POST", "/api/chat/announcement") => {
            let body: Value = parse_body_json(&req.body);
            let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("").trim();
            if msg.is_empty() {
                let _ = send_json_error(&mut stream, 400, "El texto del anuncio está vacío.");
                return;
            }
            let color = body.get("color").and_then(|v| v.as_str()).unwrap_or("primary");
            let targets = extract_targets(&body);
            let resolved = resolve_target_list(&targets);
            let mut results = Map::new();
            let mut any_ok = false;
            let formatted = format!("📢 {msg}");

            for plat in resolved {
                if plat == "twitch" {
                    match ctx.eventsub.send_announcement(msg, color) {
                        Ok(_) => {
                            any_ok = true;
                            let comp = ctx.state.companion_snapshot();
                            let login = comp
                                .pointer("/twitchAuth/login")
                                .and_then(|v| v.as_str())
                                .unwrap_or("comfygamers");
                            let badges = json!([{ "type": "broadcaster", "label": "ANUNCIO", "icon": "📢" }]);
                            let _ = ctx
                                .chat_router
                                .inject_local_message("twitch", login, msg, "#ffb800", badges, false);
                            results.insert("twitch".to_string(), json!({ "ok": true }));
                        }
                        Err(e) => {
                            results.insert("twitch".to_string(), json!({ "ok": false, "error": e }));
                        }
                    }
                } else {
                    match ctx.chat_router.send_to_platform(plat, &formatted) {
                        Ok(()) => {
                            any_ok = true;
                            results.insert(plat.to_string(), json!({ "ok": true }));
                        }
                        Err(e) => {
                            results.insert(plat.to_string(), json!({ "ok": false, "error": e }));
                        }
                    }
                }
            }
            let _ = send_json(&mut stream, 200, &json!({ "ok": any_ok, "results": Value::Object(results) }));
        }

        ("POST", "/api/chat/shoutout") => {
            let body: Value = parse_body_json(&req.body);
            let target = body
                .get("target")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .trim_start_matches('@')
                .to_string();
            if target.is_empty() {
                let _ = send_json_error(&mut stream, 400, "Ingresa el usuario para hacer Shoutout.");
                return;
            }
            let targets = extract_targets(&body);
            let resolved = resolve_target_list(&targets);
            let mut results = Map::new();
            let mut any_ok = false;
            let so_text = format!("📣 ¡Vayan a seguir a @{target}!");

            for plat in resolved {
                if plat == "twitch" {
                    match ctx.eventsub.send_shoutout(&target) {
                        Ok(_) => {
                            any_ok = true;
                            results.insert("twitch".to_string(), json!({ "ok": true }));
                        }
                        Err(e) => {
                            results.insert("twitch".to_string(), json!({ "ok": false, "error": e }));
                        }
                    }
                } else {
                    match ctx.chat_router.send_to_platform(plat, &so_text) {
                        Ok(()) => {
                            any_ok = true;
                            results.insert(plat.to_string(), json!({ "ok": true }));
                        }
                        Err(e) => {
                            results.insert(plat.to_string(), json!({ "ok": false, "error": e }));
                        }
                    }
                }
            }
            let _ = send_json(&mut stream, 200, &json!({ "ok": any_ok, "results": Value::Object(results) }));
        }

        ("POST", "/api/stream/sync") => {
            let body: Value = parse_body_json(&req.body);
            let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            let game = body.get("game").and_then(|v| v.as_str()).unwrap_or("").trim();
            let description = body.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let tags_val = body.get("tags").cloned().unwrap_or_else(|| json!([]));
            let targets = extract_targets(&body);
            let resolved = resolve_target_list(&targets);

            let mut results = Map::new();
            let mut any_ok = false;

            for plat in resolved {
                match plat {
                    "twitch" => {
                        let mut p = Map::new();
                        if !title.is_empty() {
                            p.insert("title".to_string(), Value::String(title.to_string()));
                        }
                        if !game.is_empty() {
                            p.insert("game".to_string(), Value::String(game.to_string()));
                        }
                        if tags_val.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                            p.insert("tags".to_string(), tags_val.clone());
                        }
                        match ctx.eventsub.update_channel_info(&Value::Object(p)) {
                            Ok(_) => {
                                any_ok = true;
                                results.insert("twitch".to_string(), json!({ "ok": true }));
                            }
                            Err(e) => {
                                results.insert("twitch".to_string(), json!({ "ok": false, "error": e }));
                            }
                        }
                    }
                    "kick" => {
                        let mut p = Map::new();
                        if !title.is_empty() {
                            p.insert("title".to_string(), Value::String(title.to_string()));
                        }
                        if !game.is_empty() {
                            p.insert("categoryName".to_string(), Value::String(game.to_string()));
                        }
                        if tags_val.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                            p.insert("custom_tags".to_string(), tags_val.clone());
                        }
                        match ctx.kick.update_channel_info(&Value::Object(p)) {
                            Ok(_) => {
                                any_ok = true;
                                results.insert("kick".to_string(), json!({ "ok": true }));
                            }
                            Err(e) => {
                                results.insert("kick".to_string(), json!({ "ok": false, "error": e }));
                            }
                        }
                    }
                    "youtube" => {
                        let mut p = Map::new();
                        if !title.is_empty() {
                            p.insert("title".to_string(), Value::String(title.to_string()));
                        }
                        if !description.trim().is_empty() {
                            p.insert("description".to_string(), Value::String(description.to_string()));
                        }
                        if tags_val.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                            p.insert("tags".to_string(), tags_val.clone());
                        }
                        match ctx.youtube.update_channel_info(&Value::Object(p)) {
                            Ok(_) => {
                                any_ok = true;
                                results.insert("youtube".to_string(), json!({ "ok": true }));
                            }
                            Err(e) => {
                                results.insert("youtube".to_string(), json!({ "ok": false, "error": e }));
                            }
                        }
                    }
                    _ => {}
                }
            }

            let _ = send_json(&mut stream, 200, &json!({ "ok": any_ok, "results": Value::Object(results) }));
        }

        // ==================== KICK AUTH & CONTROL ROUTES ====================
        ("GET", "/auth/kick/callback") => {
            const KICK_CALLBACK_HTML: &str = r##"<!DOCTYPE html>
<html lang="es">
<head>
  <meta charset="UTF-8" />
  <title>Conectando con Kick...</title>
  <style>
    body { margin:0; font-family:'Segoe UI',sans-serif; background:#0d1310; color:#f4f4f8; display:flex; align-items:center; justify-content:center; height:100vh; }
    .box { background:#132018; border:2px solid #53fc18; border-radius:16px; padding:28px 34px; max-width:440px; text-align:center; box-shadow:0 14px 40px rgba(0,0,0,0.5); }
    h2 { margin:0 0 10px; font-size:20px; }
    p { margin:0; font-size:14px; color:#b8d8be; line-height:1.5; }
    .back-link { display:inline-block; margin-top:16px; padding:7px 14px; border-radius:8px; border:1px solid #3c7a2a; color:#d4f5ca; text-decoration:none; font-size:12px; }
    .back-link:hover { background:#1f3828; }
  </style>
</head>
<body>
  <div class="box">
    <h2 id="st-title">🔄 Procesando autorización de Kick...</h2>
    <p id="st-desc">Intercambiando código PKCE y conectando canal...</p>
    <a id="open-web-link" class="back-link" href="/" style="display:none;">Abrir panel en navegador</a>
  </div>
  <script>
    (async function() {
      const titleEl = document.getElementById('st-title');
      const descEl = document.getElementById('st-desc');
      const linkEl = document.getElementById('open-web-link');
      const q = new URLSearchParams(window.location.search);
      const code = q.get('code');
      const state = q.get('state');
      const err = q.get('error_description') || q.get('error');
      if (err || !code || !state) {
        titleEl.textContent = '❌ No se recibió autorización de Kick';
        descEl.textContent = err || 'Autorización cancelada o incompleta.';
        return;
      }
      try {
        const res = await fetch('/api/kick/oauth/exchange', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ code, state })
        });
        const data = await res.json();
        if (!res.ok || data.ok === false) throw new Error(data.error || 'Error intercambiando código');
        const user = data.user || {};
        titleEl.textContent = '✅ Kick @' + (user.slug || user.username || 'conectado') + ' listo';
        if (window.opener && !window.opener.closed) {
          try { window.opener.postMessage({ type: 'kick-auth-ok', slug: user.slug || '', username: user.username || '' }, '*'); } catch {}
          descEl.textContent = 'Chat y API de Kick conectados. Esta ventana se cerrará automáticamente...';
          setTimeout(() => { window.close(); }, 900);
        } else {
          fetch('/api/window/focus', { method: 'POST' }).catch(() => {});
          descEl.textContent = 'Conectado correctamente. Ya podés cerrar esta pestaña y volver a Comfy Companion Plus.';
          linkEl.style.display = 'inline-block';
        }
      } catch (e) {
        titleEl.textContent = '❌ Error conectando Kick';
        descEl.textContent = e.message;
      }
    })();
  </script>
</body>
</html>"##;
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                KICK_CALLBACK_HTML.as_bytes(),
                &[("Cache-Control", "no-store")],
            );
        }

        ("POST", "/api/kick/config") => {
            let body: Value = parse_body_json(&req.body);
            let prev_buid = ctx
                .state
                .companion_snapshot()
                .pointer("/kickConfig/broadcasterUserId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let mut cfg_patch = Map::new();
            if let Some(en) = body.get("enabled").and_then(|v| v.as_bool()) {
                cfg_patch.insert("enabled".to_string(), Value::Bool(en));
            }
            if let Some(ch) = body.get("channel").and_then(|v| v.as_str()) {
                cfg_patch.insert("channel".to_string(), Value::String(normalize_kick_slug(ch)));
            }
            for key in ["channelId", "chatroomId", "broadcasterUserId", "pusherKey", "pusherCluster"] {
                if let Some(v) = body.get(key).and_then(|x| x.as_str()) {
                    cfg_patch.insert(key.to_string(), Value::String(v.trim().to_string()));
                }
            }

            let mut auth_patch = Map::new();
            if let Some(raw_broker) = body.get("authBrokerUrl").and_then(|v| v.as_str()) {
                match crate::kick_client::normalize_broker_url(raw_broker) {
                    Ok(clean_broker) => {
                        auth_patch.insert("authBrokerUrl".to_string(), Value::String(clean_broker));
                    }
                    Err(e) => {
                        let _ = send_json_error(&mut stream, 400, &e);
                        return;
                    }
                }
            }
            if let Some(cid) = body.get("clientId").and_then(|v| v.as_str()) {
                let t = cid.trim();
                if !t.is_empty() {
                    auth_patch.insert("clientId".to_string(), Value::String(t.to_string()));
                }
            }
            if body.get("clearClientSecret").and_then(|v| v.as_bool()).unwrap_or(false) {
                auth_patch.insert("clientSecret".to_string(), Value::String(String::new()));
            } else if let Some(sec) = body.get("clientSecret").and_then(|v| v.as_str()) {
                let t = sec.trim();
                if !t.is_empty() && t != "***configured***" {
                    auth_patch.insert("clientSecret".to_string(), Value::String(t.to_string()));
                }
            }

            let mut root = Map::new();
            if !cfg_patch.is_empty() {
                root.insert("kickConfig".to_string(), Value::Object(cfg_patch));
            }
            if !auth_patch.is_empty() {
                root.insert("kickAuth".to_string(), Value::Object(auth_patch));
            }
            let updated = if !root.is_empty() {
                ctx.state.update_companion(&Value::Object(root))
            } else {
                ctx.state.sanitized_companion_state()
            };

            let new_buid = updated
                .pointer("/kickConfig/broadcasterUserId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !new_buid.is_empty() && new_buid != prev_buid {
                ctx.emotes.spawn_load_all(Arc::clone(&ctx.state));
            }

            ctx.kick.reconnect();
            let st = ctx.state.status_snapshot();
            ctx.state.ws_hub.broadcast("status:update", st.clone());
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "state": updated, "status": st }));
        }

        ("POST", "/api/kick/oauth/start") => {
            let body: Value = parse_body_json(&req.body);
            let mode = body.get("mode").and_then(|v| v.as_str()).unwrap_or("direct");
            let res = if mode.eq_ignore_ascii_case("broker") {
                let broker_url = body.get("brokerUrl").and_then(|v| v.as_str()).unwrap_or("");
                let redirect_host = body.get("redirectHost").and_then(|v| v.as_str()).unwrap_or("127.0.0.1");
                ctx.kick.build_broker_oauth_authorize_url(broker_url, redirect_host)
            } else {
                let client_id = body.get("clientId").and_then(|v| v.as_str()).unwrap_or("");
                let client_secret = body.get("clientSecret").and_then(|v| v.as_str()).unwrap_or("");
                let redirect_uri = body.get("redirectUri").and_then(|v| v.as_str()).unwrap_or("");
                ctx.kick.build_oauth_authorize_url(client_id, client_secret, redirect_uri)
            };
            match res {
                Ok(val) => { let _ = send_json(&mut stream, 200, &val); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/kick/oauth/exchange") => {
            let body: Value = parse_body_json(&req.body);
            let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let state_param = body.get("state").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.kick.exchange_oauth_code(code, state_param) {
                Ok(user) => {
                    let label = user
                        .get("slug")
                        .or_else(|| user.get("username"))
                        .and_then(|v| v.as_str())
                        .map(|s| format!("@{s}"))
                        .unwrap_or_default();
                    let st = ctx.state.status_snapshot();
                    ctx.state.ws_hub.broadcast("status:update", st);
                    ctx.state.ws_hub.broadcast(
                        "auth:update",
                        json!({ "platform": "kick", "connected": true, "label": label }),
                    );
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "user": user }));
                }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/kick/token") => {
            let body: Value = parse_body_json(&req.body);
            let access_token = body.get("accessToken").and_then(|v| v.as_str()).unwrap_or("");
            let refresh_token = body.get("refreshToken").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.kick.save_direct_token(access_token, refresh_token) {
                Ok(user) => {
                    let label = user
                        .get("slug")
                        .or_else(|| user.get("username"))
                        .and_then(|v| v.as_str())
                        .map(|s| format!("@{s}"))
                        .unwrap_or_default();
                    let st = ctx.state.status_snapshot();
                    ctx.state.ws_hub.broadcast("status:update", st);
                    ctx.state.ws_hub.broadcast(
                        "auth:update",
                        json!({ "platform": "kick", "connected": true, "label": label }),
                    );
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "user": user }));
                }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/kick/disconnect") => {
            ctx.kick.disconnect_auth();
            let st = ctx.state.status_snapshot();
            ctx.state.ws_hub.broadcast("status:update", st);
            ctx.state.ws_hub.broadcast(
                "auth:update",
                json!({ "platform": "kick", "connected": false, "label": "" }),
            );
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        ("GET", "/api/kick/channel") => {
            match ctx.kick.get_channel_info() {
                Ok(val) => { let _ = send_json(&mut stream, 200, &val); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("GET", "/api/kick/categories") => {
            let q = req.query.get("q").map(|s| s.as_str()).unwrap_or("");
            match ctx.kick.search_categories(q) {
                Ok(val) => { let _ = send_json(&mut stream, 200, &val); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/kick/channel") => {
            let body: Value = parse_body_json(&req.body);
            match ctx.kick.update_channel_info(&body) {
                Ok(val) => { let _ = send_json(&mut stream, 200, &val); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/kick/chat/send") => {
            let body: Value = parse_body_json(&req.body);
            let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.kick.send_chat_message(msg) {
                Ok(()) => { let _ = send_json(&mut stream, 200, &json!({ "ok": true })); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/kick/moderation/ban") => {
            let body: Value = parse_body_json(&req.body);
            let user_id = body
                .get("userId")
                .or_else(|| body.get("user_id"))
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(0);
            if user_id == 0 {
                let _ = send_json_error(&mut stream, 400, "userId inválido");
                return;
            }
            let duration = body.get("durationMinutes").and_then(|v| v.as_u64());
            let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.kick.ban_or_timeout_user(user_id, duration, reason) {
                Ok(val) => { let _ = send_json(&mut stream, 200, &json!({ "ok": true, "result": val })); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        // ==================== YOUTUBE AUTH & CONTROL ROUTES ====================
        ("GET", "/auth/youtube/callback") => {
            const YT_CALLBACK_HTML: &str = r##"<!DOCTYPE html>
<html lang="es">
<head>
  <meta charset="UTF-8" />
  <title>Conectando con YouTube...</title>
  <style>
    body { margin:0; font-family:'Segoe UI',sans-serif; background:#140c10; color:#f4f4f8; display:flex; align-items:center; justify-content:center; height:100vh; }
    .box { background:#221218; border:2px solid #ff0033; border-radius:16px; padding:28px 34px; max-width:440px; text-align:center; box-shadow:0 14px 40px rgba(0,0,0,0.5); }
    h2 { margin:0 0 10px; font-size:20px; }
    p { margin:0; font-size:14px; color:#d8b8c0; line-height:1.5; }
    .back-link { display:inline-block; margin-top:16px; padding:7px 14px; border-radius:8px; border:1px solid #8a2c40; color:#f5d4dc; text-decoration:none; font-size:12px; }
    .back-link:hover { background:#3a1822; }
  </style>
</head>
<body>
  <div class="box">
    <h2 id="st-title">🔄 Procesando autorización de Google / YouTube...</h2>
    <p id="st-desc">Validando código PKCE y cargando canal...</p>
    <a id="open-web-link" class="back-link" href="/" style="display:none;">Abrir panel en navegador</a>
  </div>
  <script>
    (async function() {
      const titleEl = document.getElementById('st-title');
      const descEl = document.getElementById('st-desc');
      const linkEl = document.getElementById('open-web-link');
      const q = new URLSearchParams(window.location.search);
      const code = q.get('code');
      const state = q.get('state');
      const err = q.get('error_description') || q.get('error');
      if (err || !code || !state) {
        titleEl.textContent = '❌ No se recibió autorización de YouTube';
        descEl.textContent = err || 'Autorización cancelada o incompleta.';
        return;
      }
      try {
        const res = await fetch('/api/youtube/oauth/exchange', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ code, state })
        });
        const data = await res.json();
        if (!res.ok || data.ok === false) throw new Error(data.error || 'Error intercambiando código');
        const ch = data.channel || {};
        titleEl.textContent = '✅ YouTube ' + (ch.channelTitle || 'conectado') + ' listo';
        if (window.opener && !window.opener.closed) {
          try { window.opener.postMessage({ type: 'youtube-auth-ok', channelTitle: ch.channelTitle || '' }, '*'); } catch {}
          descEl.textContent = 'Data API v3 y Chat listos. Esta ventana se cerrará automáticamente...';
          setTimeout(() => { window.close(); }, 900);
        } else {
          fetch('/api/window/focus', { method: 'POST' }).catch(() => {});
          descEl.textContent = 'Conectado correctamente. Ya podés cerrar esta pestaña y volver a Comfy Companion Plus.';
          linkEl.style.display = 'inline-block';
        }
      } catch (e) {
        titleEl.textContent = '❌ Error conectando YouTube';
        descEl.textContent = e.message;
      }
    })();
  </script>
</body>
</html>"##;
            let _ = send_response(
                &mut stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                YT_CALLBACK_HTML.as_bytes(),
                &[("Cache-Control", "no-store")],
            );
        }

        ("POST", "/api/youtube/config") => {
            let body: Value = parse_body_json(&req.body);
            let mut cfg_patch = Map::new();
            if let Some(en) = body.get("enabled").and_then(|v| v.as_bool()) {
                cfg_patch.insert("enabled".to_string(), Value::Bool(en));
            }
            if let Some(h) = body.get("channelHandle").and_then(|v| v.as_str()) {
                cfg_patch.insert("channelHandle".to_string(), Value::String(h.trim().to_string()));
            }
            if let Some(cid) = body.get("channelId").and_then(|v| v.as_str()) {
                cfg_patch.insert("channelId".to_string(), Value::String(cid.trim().to_string()));
            }
            if let Some(vid_raw) = body.get("videoId").and_then(|v| v.as_str()) {
                let clean = if vid_raw.trim().is_empty() {
                    String::new()
                } else {
                    parse_youtube_video_id(vid_raw).unwrap_or_else(|| vid_raw.trim().to_string())
                };
                cfg_patch.insert("videoId".to_string(), Value::String(clean));
            }
            if let Some(lcid) = body.get("liveChatId").and_then(|v| v.as_str()) {
                cfg_patch.insert("liveChatId".to_string(), Value::String(lcid.trim().to_string()));
            }
            if let Some(mode) = body.get("mode").and_then(|v| v.as_str()) {
                let m = match mode.trim().to_ascii_lowercase().as_str() {
                    "public" | "api" | "auto" => mode.trim().to_ascii_lowercase(),
                    _ => "auto".to_string(),
                };
                cfg_patch.insert("mode".to_string(), Value::String(m));
            }

            let mut auth_patch = Map::new();
            if let Some(cid) = body.get("clientId").and_then(|v| v.as_str()) {
                let t = cid.trim();
                if !t.is_empty() {
                    auth_patch.insert("clientId".to_string(), Value::String(t.to_string()));
                }
            }
            if body.get("clearClientSecret").and_then(|v| v.as_bool()).unwrap_or(false) {
                auth_patch.insert("clientSecret".to_string(), Value::String(String::new()));
            } else if let Some(sec) = body.get("clientSecret").and_then(|v| v.as_str()) {
                let t = sec.trim();
                if !t.is_empty() && t != "***configured***" {
                    auth_patch.insert("clientSecret".to_string(), Value::String(t.to_string()));
                }
            }
            if body.get("clearApiKey").and_then(|v| v.as_bool()).unwrap_or(false) {
                auth_patch.insert("apiKey".to_string(), Value::String(String::new()));
            } else if let Some(ak) = body.get("apiKey").and_then(|v| v.as_str()) {
                let t = ak.trim();
                if !t.is_empty() && t != "***configured***" {
                    auth_patch.insert("apiKey".to_string(), Value::String(t.to_string()));
                }
            }

            let mut root = Map::new();
            if !cfg_patch.is_empty() {
                root.insert("youtubeConfig".to_string(), Value::Object(cfg_patch));
            }
            if !auth_patch.is_empty() {
                root.insert("youtubeAuth".to_string(), Value::Object(auth_patch));
            }
            let updated = if !root.is_empty() {
                ctx.state.update_companion(&Value::Object(root))
            } else {
                ctx.state.sanitized_companion_state()
            };

            ctx.youtube.reconnect();
            let st = ctx.state.status_snapshot();
            ctx.state.ws_hub.broadcast("status:update", st.clone());
            let _ = send_json(&mut stream, 200, &json!({ "ok": true, "state": updated, "status": st }));
        }

        ("POST", "/api/youtube/oauth/start") => {
            let body: Value = parse_body_json(&req.body);
            let client_id = body.get("clientId").and_then(|v| v.as_str()).unwrap_or("");
            let client_secret = body.get("clientSecret").and_then(|v| v.as_str()).unwrap_or("");
            let redirect_uri = body.get("redirectUri").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.youtube.build_oauth_authorize_url(client_id, client_secret, redirect_uri) {
                Ok(val) => { let _ = send_json(&mut stream, 200, &val); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/youtube/oauth/exchange") => {
            let body: Value = parse_body_json(&req.body);
            let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let state_param = body.get("state").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.youtube.exchange_oauth_code(code, state_param) {
                Ok(ch) => {
                    let label = ch
                        .get("channelTitle")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let st = ctx.state.status_snapshot();
                    ctx.state.ws_hub.broadcast("status:update", st);
                    ctx.state.ws_hub.broadcast(
                        "auth:update",
                        json!({ "platform": "youtube", "connected": true, "label": label }),
                    );
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "channel": ch }));
                }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/youtube/token") => {
            let body: Value = parse_body_json(&req.body);
            let access_token = body.get("accessToken").and_then(|v| v.as_str()).unwrap_or("");
            let refresh_token = body.get("refreshToken").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.youtube.save_direct_token(access_token, refresh_token) {
                Ok(ch) => {
                    let label = ch
                        .get("channelTitle")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let st = ctx.state.status_snapshot();
                    ctx.state.ws_hub.broadcast("status:update", st);
                    ctx.state.ws_hub.broadcast(
                        "auth:update",
                        json!({ "platform": "youtube", "connected": true, "label": label }),
                    );
                    let _ = send_json(&mut stream, 200, &json!({ "ok": true, "channel": ch }));
                }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/youtube/disconnect") => {
            ctx.youtube.disconnect_auth();
            let st = ctx.state.status_snapshot();
            ctx.state.ws_hub.broadcast("status:update", st);
            ctx.state.ws_hub.broadcast(
                "auth:update",
                json!({ "platform": "youtube", "connected": false, "label": "" }),
            );
            let _ = send_json(&mut stream, 200, &json!({ "ok": true }));
        }

        ("GET", "/api/youtube/channel") => {
            match ctx.youtube.get_channel_info() {
                Ok(val) => { let _ = send_json(&mut stream, 200, &val); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/youtube/channel") => {
            let body: Value = parse_body_json(&req.body);
            match ctx.youtube.update_channel_info(&body) {
                Ok(val) => { let _ = send_json(&mut stream, 200, &val); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        ("POST", "/api/youtube/chat/send") => {
            let body: Value = parse_body_json(&req.body);
            let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
            match ctx.youtube.send_chat_message(msg) {
                Ok(()) => { let _ = send_json(&mut stream, 200, &json!({ "ok": true })); }
                Err(e) => { let _ = send_json_error(&mut stream, 400, &e); }
            }
        }

        _ => {
            let _ = send_json_error(&mut stream, 404, "Ruta no encontrada en ComfyGamers Companion");
        }
    }
}

fn extract_targets(body: &Value) -> Vec<String> {
    body.get("targets")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_target_list(targets: &[String]) -> Vec<&'static str> {
    if targets.is_empty() || targets.iter().any(|t| t.trim().eq_ignore_ascii_case("all")) {
        return vec!["twitch", "kick", "youtube"];
    }
    let mut out = Vec::new();
    for t in targets {
        let norm = crate::state::normalize_platform(t);
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn parse_body_json(body: &[u8]) -> Value {
    if body.is_empty() {
        return json!({});
    }
    serde_json::from_slice(body).unwrap_or_else(|_| json!({}))
}

fn handle_sse(mut stream: TcpStream, state: Arc<AppState>) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let headers = "HTTP/1.1 200 OK\r\n\
        Content-Type: text/event-stream; charset=utf-8\r\n\
        Cache-Control: no-cache\r\n\
        Connection: keep-alive\r\n\
        X-Accel-Buffering: no\r\n\
        Access-Control-Allow-Origin: *\r\n\r\n";

    if stream.write_all(headers.as_bytes()).is_err() {
        return;
    }

    let (mut last_state_v, mut last_reload_v) = state.versions();
    if send_sse_event(&mut stream, "state", &state.public_payload()).is_err() {
        return;
    }

    while !state.is_shutdown() {
        let (state_changed, reload_changed, shutdown, new_s, new_r) =
            state.wait_for_change(last_state_v, last_reload_v, Duration::from_secs(15));
        if shutdown {
            break;
        }
        last_state_v = new_s;
        last_reload_v = new_r;

        if reload_changed {
            if stream
                .write_all(b"event: reload\ndata: {}\n\n")
                .and_then(|_| stream.flush())
                .is_err()
            {
                break;
            }
        } else if state_changed {
            if send_sse_event(&mut stream, "state", &state.public_payload()).is_err() {
                break;
            }
        } else if stream
            .write_all(b": keepalive\n\n")
            .and_then(|_| stream.flush())
            .is_err()
        {
            break;
        }
    }
}

fn handle_audio_sse(mut stream: TcpStream, state: Arc<AppState>, audio_viz: Arc<AudioViz>) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let headers = "HTTP/1.1 200 OK\r\n\
        Content-Type: text/event-stream; charset=utf-8\r\n\
        Cache-Control: no-cache\r\n\
        Connection: keep-alive\r\n\
        X-Accel-Buffering: no\r\n\
        Access-Control-Allow-Origin: *\r\n\r\n";

    if stream.write_all(headers.as_bytes()).is_err() {
        return;
    }

    let _sub_guard = audio_viz.subscribe();
    let (mut last_seq, first_frame) = audio_viz.latest_with_seq();
    let mut was_active = first_frame.a;
    if send_sse_event(&mut stream, "audio", &first_frame).is_err() {
        return;
    }

    let mut last_write = std::time::Instant::now();
    while !state.is_shutdown() {
        thread::sleep(Duration::from_millis(if was_active { 33 } else { 180 }));
        let (seq, frame) = audio_viz.latest_with_seq();
        if seq != last_seq && (frame.a || was_active) {
            last_seq = seq;
            was_active = frame.a;
            if send_sse_event(&mut stream, "audio", &frame).is_err() {
                break;
            }
            last_write = std::time::Instant::now();
        } else {
            was_active = frame.a;
            if last_write.elapsed() >= Duration::from_secs(10) {
                if stream
                    .write_all(b": keepalive\n\n")
                    .and_then(|_| stream.flush())
                    .is_err()
                {
                    break;
                }
                last_write = std::time::Instant::now();
            }
        }
    }
}

fn send_sse_event<T: serde::Serialize>(
    stream: &mut TcpStream,
    event_name: &str,
    data: &T,
) -> std::io::Result<()> {
    let json = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    let msg = format!("event: {event_name}\ndata: {json}\n\n");
    stream.write_all(msg.as_bytes())?;
    stream.flush()
}

#[derive(Deserialize, Default)]
struct ConfigPatch {
    active_skin: Option<String>,
    preferred_source: Option<String>,
    ignored_sources: Option<Vec<String>>,
    hide_when_paused: Option<bool>,
    hide_when_stopped: Option<bool>,
    show_artwork: Option<bool>,
    show_progress: Option<bool>,
    show_source_badge: Option<bool>,
    open_dashboard_on_start: Option<bool>,
    widget_scale: Option<f32>,
    use_nowbar_widget_in_obs: Option<bool>,
    viz_style: Option<String>,
    viz_position: Option<String>,
    layout_aspect: Option<String>,
    card_border_effect: Option<String>,
    cover_effect: Option<String>,
    track_transition: Option<String>,
    progress_style: Option<String>,
    widget_opacity: Option<f32>,
    show_album: Option<bool>,
    skin_options: Option<HashMap<String, Value>>,
}

fn handle_update_music_config(stream: &mut TcpStream, state: &AppState, body: &[u8]) {
    let patch: ConfigPatch = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(e) => {
            let _ = send_json_error(stream, 400, &format!("JSON inválido: {e}"));
            return;
        }
    };

    let res = state.update_config(|cfg, skins| {
        if let Some(skin) = &patch.active_skin {
            if skins.iter().any(|s| &s.id == skin) {
                cfg.active_skin = skin.clone();
            }
        }
        if let Some(src) = &patch.preferred_source {
            cfg.preferred_source = src.clone();
        }
        if let Some(ignored) = &patch.ignored_sources {
            cfg.ignored_sources = ignored.clone();
        }
        if let Some(v) = patch.hide_when_paused {
            cfg.hide_when_paused = v;
        }
        if let Some(v) = patch.hide_when_stopped {
            cfg.hide_when_stopped = v;
        }
        if let Some(v) = patch.show_artwork {
            cfg.show_artwork = v;
        }
        if let Some(v) = patch.show_progress {
            cfg.show_progress = v;
        }
        if let Some(v) = patch.show_source_badge {
            cfg.show_source_badge = v;
        }
        if let Some(v) = patch.open_dashboard_on_start {
            cfg.open_dashboard_on_start = v;
        }
        if let Some(v) = patch.widget_scale {
            cfg.widget_scale = v;
        }
        if let Some(v) = patch.use_nowbar_widget_in_obs {
            cfg.use_nowbar_widget_in_obs = v;
        }
        if let Some(v) = &patch.viz_style {
            cfg.viz_style = v.clone();
        }
        if let Some(v) = &patch.viz_position {
            cfg.viz_position = v.clone();
        }
        if let Some(v) = &patch.layout_aspect {
            cfg.layout_aspect = v.clone();
        }
        if let Some(v) = &patch.card_border_effect {
            cfg.card_border_effect = v.clone();
        }
        if let Some(v) = &patch.cover_effect {
            cfg.cover_effect = v.clone();
        }
        if let Some(v) = &patch.track_transition {
            cfg.track_transition = v.clone();
        }
        if let Some(v) = &patch.progress_style {
            cfg.progress_style = v.clone();
        }
        if let Some(v) = patch.widget_opacity {
            cfg.widget_opacity = v;
        }
        if let Some(v) = patch.show_album {
            cfg.show_album = v;
        }
        if let Some(opts) = &patch.skin_options {
            for (k, v) in opts {
                cfg.skin_options.insert(k.clone(), v.clone());
            }
        }
    });

    match res {
        Ok(cfg) => {
            let _ = send_json(stream, 200, &json!({ "ok": true, "config": cfg }));
        }
        Err(e) => {
            let _ = send_json_error(stream, 500, &e);
        }
    }
}

#[derive(Deserialize)]
struct DemoReq {
    enabled: Option<bool>,
}

fn handle_demo(stream: &mut TcpStream, state: &AppState, body: &[u8]) {
    let req: DemoReq = serde_json::from_slice(body).unwrap_or(DemoReq { enabled: None });
    let next = match req.enabled {
        Some(v) => v,
        None => !state.public_payload().demo_mode,
    };
    state.set_demo_mode(next);
    let _ = send_json(
        stream,
        200,
        &json!({ "ok": true, "demo_mode": next }),
    );
}

#[derive(Deserialize)]
struct ImportFileItem {
    path: String,
    #[serde(alias = "data_base64")]
    content_base64: String,
}

#[derive(Deserialize)]
struct ImportFilesReq {
    files: Vec<ImportFileItem>,
    #[serde(default = "default_true")]
    activate: bool,
}

fn default_true() -> bool {
    true
}

fn handle_import_files(stream: &mut TcpStream, state: &AppState, body: &[u8]) {
    let req: ImportFilesReq = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => {
            let _ = send_json_error(stream, 400, &format!("Payload inválido: {e}"));
            return;
        }
    };

    let mut entries = Vec::new();
    for item in req.files {
        match base64_decode(&item.content_base64) {
            Ok(bytes) => entries.push((item.path, bytes)),
            Err(e) => {
                let _ = send_json_error(stream, 400, &format!("Error decodificando {}: {e}", item.path));
                return;
            }
        }
    }

    match import_skin_from_entries(&state.skins_dir, entries) {
        Ok(manifest) => {
            let skins = scan_skins(&state.skins_dir);
            if req.activate {
                let _ = state.set_active_skin(&manifest.id);
            }
            state.set_skins(skins.clone(), true);
            let _ = send_json(
                stream,
                200,
                &json!({ "ok": true, "skin": manifest, "skins": skins }),
            );
        }
        Err(err) => {
            let _ = send_json_error(stream, 400, &err);
        }
    }
}

fn serve_skin_static(stream: &mut TcpStream, skins_dir: &Path, rel_raw: &str) {
    let normalized = rel_raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        let _ = send_json_error(stream, 404, "Archivo no encontrado");
        return;
    }

    let mut target = skins_dir.to_path_buf();
    for p in parts {
        target.push(p);
    }

    if !target.is_file() {
        let _ = send_json_error(stream, 404, "Archivo de skin no encontrado");
        return;
    }

    match fs::read(&target) {
        Ok(bytes) => {
            let mime = guess_mime(&target);
            let _ = send_response(
                stream,
                200,
                "OK",
                mime,
                &bytes,
                &[("Cache-Control", "no-store")],
            );
        }
        Err(_) => {
            let _ = send_json_error(stream, 500, "Error leyendo archivo de skin");
        }
    }
}

fn guess_mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        _ => "application/octet-stream",
    }
}

fn send_json<T: serde::Serialize>(stream: &mut TcpStream, status: u16, value: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let reason = if status == 200 { "OK" } else { "Error" };
    send_response(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        &body,
        &[("Cache-Control", "no-store")],
    )
}

fn send_json_error(stream: &mut TcpStream, status: u16, msg: &str) -> std::io::Result<()> {
    let body = serde_json::to_vec(&json!({ "ok": false, "error": msg })).unwrap_or_default();
    let reason = match status {
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    send_response(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        &body,
        &[("Cache-Control", "no-store")],
    )
}

fn send_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Connection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        header.push_str(k);
        header.push_str(": ");
        header.push_str(v);
        header.push_str("\r\n");
    }
    header.push_str("\r\n");

    stream.write_all(header.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

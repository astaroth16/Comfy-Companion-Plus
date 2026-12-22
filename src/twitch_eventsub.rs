use crate::community::CommunityEngine;
use crate::crypto_util::percent_encode;
use crate::state::AppState;
use crate::winhttp_client::{http_request, WinHttpWebSocket};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const TWITCH_SCOPES: &str = "moderator:read:followers channel:read:subscriptions bits:read channel:read:redemptions user:read:chat user:write:chat chat:read chat:edit channel:manage:broadcast moderator:manage:announcements moderator:manage:chat_settings moderator:manage:chat_messages moderator:manage:shoutouts moderator:read:chatters";
const SCOPES: &str = TWITCH_SCOPES;

pub struct TwitchEventSubClient {
    state: Arc<AppState>,
    community: Arc<CommunityEngine>,
    active_ws: Mutex<Option<Arc<WinHttpWebSocket>>>,
    session_gen: AtomicU64,
    device_poll_gen: AtomicU64,
    ccl_cache: Mutex<Option<Value>>,
}

impl TwitchEventSubClient {
    pub fn new(state: Arc<AppState>, community: Arc<CommunityEngine>) -> Self {
        Self {
            state,
            community,
            active_ws: Mutex::new(None),
            session_gen: AtomicU64::new(0),
            device_poll_gen: AtomicU64::new(0),
            ccl_cache: Mutex::new(None),
        }
    }

    pub fn spawn_if_configured(self: &Arc<Self>) {
        if !self.state.twitch_enabled() {
            self.state
                .update_runtime_status(|st| st.eventsub_connected = false);
            return;
        }
        let comp = self.state.companion_snapshot();
        let has_token = comp
            .get("twitchAuth")
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        if has_token {
            let my_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let es = Arc::clone(self);
            std::thread::Builder::new()
                .name("twitch-eventsub".to_string())
                .spawn(move || {
                    es.hydrate_latest_from_helix();
                    es.connect_loop("wss://eventsub.wss.twitch.tv/ws", my_gen);
                })
                .ok();
        }
    }

    pub fn stop_session(&self) {
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        let old_ws = self.active_ws.lock().ok().and_then(|mut g| g.take());
        if let Some(ws) = old_ws {
            ws.close();
        }
        self.state
            .update_runtime_status(|st| st.eventsub_connected = false);
    }

    pub fn start_device_flow(self: &Arc<Self>, client_id: &str) -> Result<Value, String> {
        let comp = self.state.companion_snapshot();
        let clean_id = if !client_id.trim().is_empty() {
            client_id.trim().to_string()
        } else {
            comp.get("twitchAuth")
                .and_then(|a| a.get("clientId"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string()
        };

        if clean_id.is_empty() {
            return Err("Ingresá un Client ID de Twitch Developer Console primero.".to_string());
        }

        self.state.update_companion(&json!({
            "twitchAuth": { "clientId": clean_id }
        }));

        let body = format!(
            "client_id={}&scopes={}",
            percent_encode(&clean_id),
            percent_encode(SCOPES)
        );
        let resp = http_request(
            "POST",
            "https://id.twitch.tv/oauth2/device",
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(body.as_bytes()),
            10_000,
        )?;

        let data: Value = serde_json::from_slice(&resp.body)
            .map_err(|_| "Respuesta inválida de Twitch OAuth".to_string())?;
        if resp.status < 200 || resp.status >= 300 {
            let msg = data
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Error iniciando Device Flow");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }

        let device_code = data
            .get("device_code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let interval = data
            .get("interval")
            .and_then(|v| v.as_u64())
            .unwrap_or(5)
            .clamp(5, 60);

        let poll_gen = self.device_poll_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let es = Arc::clone(self);
        std::thread::Builder::new()
            .name("twitch-device-poll".to_string())
            .spawn(move || {
                for _ in 0..60 {
                    for _ in 0..(interval * 4) {
                        if es.state.is_shutdown()
                            || es.device_poll_gen.load(Ordering::SeqCst) != poll_gen
                        {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    if es.state.is_shutdown()
                        || es.device_poll_gen.load(Ordering::SeqCst) != poll_gen
                    {
                        break;
                    }
                    let body = format!(
                        "client_id={}&scopes={}&device_code={}&grant_type={}",
                        percent_encode(&clean_id),
                        percent_encode(SCOPES),
                        percent_encode(&device_code),
                        percent_encode("urn:ietf:params:oauth:grant-type:device_code")
                    );
                    if let Ok(r) = http_request(
                        "POST",
                        "https://id.twitch.tv/oauth2/token",
                        &[("Content-Type", "application/x-www-form-urlencoded")],
                        Some(body.as_bytes()),
                        8000,
                    ) {
                        if r.status >= 200 && r.status < 300 {
                            if let Ok(tok_json) = serde_json::from_slice::<Value>(&r.body) {
                                if let Some(tok) =
                                    tok_json.get("access_token").and_then(|v| v.as_str())
                                {
                                    let _ = es.save_and_connect_token(&clean_id, tok);
                                    break;
                                }
                            }
                        } else if let Ok(err_json) = serde_json::from_slice::<Value>(&r.body) {
                            let err_msg = err_json
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !err_msg.contains("authorization_pending")
                                && !err_msg.contains("slow_down")
                            {
                                break;
                            }
                        }
                    }
                }
            })
            .ok();

        Ok(data)
    }

    pub fn save_and_connect_token(
        self: &Arc<Self>,
        client_id: &str,
        access_token: &str,
    ) -> Result<Value, String> {
        let clean_tok = access_token
            .trim()
            .trim_start_matches("oauth:")
            .trim_start_matches("OAUTH:")
            .to_string();
        if clean_tok.is_empty() {
            return Err("El Access Token de Twitch está vacío.".to_string());
        }

        let auth_hdr = format!("OAuth {clean_tok}");
        let resp = http_request(
            "GET",
            "https://id.twitch.tv/oauth2/validate",
            &[("Authorization", &auth_hdr)],
            None,
            10_000,
        )?;
        if resp.status < 200 || resp.status >= 300 {
            return Err("El Access Token de Twitch no es válido o expiró.".to_string());
        }

        let val_data: Value = serde_json::from_slice(&resp.body)
            .map_err(|_| "Respuesta inválida al validar token".to_string())?;
        let resolved_client_id = if !client_id.trim().is_empty() {
            client_id.trim().to_string()
        } else {
            val_data
                .get("client_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let login = val_data
            .get("login")
            .and_then(|v| v.as_str())
            .unwrap_or("comfygamers")
            .to_string();
        let user_id = val_data
            .get("user_id")
            .and_then(|v| v.as_str())
            .unwrap_or("27358087")
            .to_string();
        let scopes = val_data.get("scopes").cloned().unwrap_or_else(|| json!([]));
        let expires_in = val_data
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        self.state.update_companion(&json!({
            "channel": login,
            "channelId": user_id,
            "twitchAuth": {
                "clientId": resolved_client_id,
                "accessToken": clean_tok,
                "userId": user_id,
                "login": login,
                "scopes": scopes,
                "expiresIn": expires_in
            }
        }));
        self.state
            .ws_hub
            .broadcast("status:update", self.state.status_snapshot());

        self.device_poll_gen.fetch_add(1, Ordering::SeqCst);
        let my_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let old_ws = self.active_ws.lock().ok().and_then(|mut g| g.take());
        if let Some(ws) = old_ws {
            ws.close();
        }

        let es = Arc::clone(self);
        std::thread::Builder::new()
            .name("twitch-eventsub".to_string())
            .spawn(move || {
                es.hydrate_latest_from_helix();
                es.connect_loop("wss://eventsub.wss.twitch.tv/ws", my_gen);
            })
            .ok();

        Ok(val_data)
    }

    pub fn disconnect(&self) {
        self.device_poll_gen.fetch_add(1, Ordering::SeqCst);
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        self.state.update_companion(&json!({
            "twitchAuth": {
                "accessToken": "",
                "scopes": [],
                "expiresIn": 0
            }
        }));
        let old_ws = self.active_ws.lock().ok().and_then(|mut g| g.take());
        if let Some(ws) = old_ws {
            ws.close();
        }
        self.state
            .update_runtime_status(|st| st.eventsub_connected = false);
        self.state
            .ws_hub
            .broadcast("status:update", self.state.status_snapshot());
    }

    pub fn create_quick_token_link(&self) -> Value {
        let wanted: std::collections::HashSet<&str> = TWITCH_SCOPES.split_whitespace().collect();
        let mut scope_ids: Vec<u64> = Vec::new();

        if let Ok(resp) = http_request(
            "GET",
            "https://twitchtokengenerator.com/api/v2/scopes",
            &[("Accept", "application/json")],
            None,
            5_000,
        ) {
            if resp.status >= 200 && resp.status < 300 {
                if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                    let list = val
                        .as_array()
                        .or_else(|| val.get("data").and_then(|v| v.as_array()))
                        .or_else(|| val.get("scopes").and_then(|v| v.as_array()));
                    if let Some(arr) = list {
                        for item in arr {
                            let sname = item
                                .get("scope")
                                .or_else(|| item.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if wanted.contains(sname) {
                                if let Some(id) = item.get("id").and_then(|v| v.as_u64()) {
                                    scope_ids.push(id);
                                }
                            }
                        }
                    }
                }
            }
        }

        if !scope_ids.is_empty() {
            let body = json!({ "auth": "stay", "scope_ids": scope_ids }).to_string();
            if let Ok(resp) = http_request(
                "POST",
                "https://twitchtokengenerator.com/api/v2/quick-links",
                &[("Content-Type", "application/json"), ("Accept", "application/json")],
                Some(body.as_bytes()),
                5_000,
            ) {
                if resp.status >= 200 && resp.status < 300 {
                    if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                        if let Some(url) = val.get("url").and_then(|v| v.as_str()) {
                            return json!({
                                "ok": true,
                                "url": url,
                                "mode": "quick-link",
                                "scopes": TWITCH_SCOPES
                            });
                        }
                    }
                }
            }
        }

        json!({
            "ok": true,
            "url": "https://twitchtokengenerator.com/",
            "mode": "manual-site",
            "scopes": TWITCH_SCOPES
        })
    }

    fn helix_creds(&self) -> Result<(String, String, String), String> {
        let comp = self.state.companion_snapshot();
        let auth = comp.get("twitchAuth");
        let client_id = auth
            .and_then(|a| a.get("clientId"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let token = auth
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let user_id = auth
            .and_then(|a| a.get("userId"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if client_id.is_empty() || token.is_empty() || user_id.is_empty() {
            return Err("Primero conecta tu cuenta de Twitch.".to_string());
        }
        Ok((client_id, token, user_id))
    }

    fn helix_call(&self, method: &str, url: &str, body: Option<&Value>) -> Result<Value, String> {
        let (client_id, token, _) = self.helix_creds()?;
        let bearer = format!("Bearer {token}");
        let body_str = body.map(|b| b.to_string());
        let resp = if let Some(ref b) = body_str {
            let hdrs = [
                ("Client-Id", client_id.as_str()),
                ("Authorization", bearer.as_str()),
                ("Content-Type", "application/json"),
            ];
            http_request(method, url, &hdrs, Some(b.as_bytes()), 10_000)?
        } else {
            let hdrs = [
                ("Client-Id", client_id.as_str()),
                ("Authorization", bearer.as_str()),
            ];
            http_request(method, url, &hdrs, None, 10_000)?
        };

        let parsed: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
        if resp.status < 200 || resp.status >= 300 {
            let msg = parsed
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Error de Twitch Helix API");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }
        Ok(parsed)
    }

    pub fn send_helix_chat_message(&self, message: &str) -> Result<Value, String> {
        let (_, _, uid) = self.helix_creds()?;
        let clean: String = message.replace(['\r', '\n'], " ").trim().chars().take(500).collect();
        if clean.is_empty() {
            return Err("El mensaje está vacío.".to_string());
        }
        let body = json!({
            "broadcaster_id": uid,
            "sender_id": uid,
            "message": clean
        });
        self.helix_call("POST", "https://api.twitch.tv/helix/chat/messages", Some(&body))
    }

    pub fn fetch_channel_chatters(&self) -> Result<Vec<Value>, String> {
        let (_, _, uid) = self.helix_creds()?;
        let url = format!(
            "https://api.twitch.tv/helix/chat/chatters?broadcaster_id={uid}&moderator_id={uid}&first=100"
        );
        let resp = self.helix_call("GET", &url, None).map_err(|e| {
            if e.contains("401") || e.contains("403") {
                "Tu token de Twitch no tiene el permiso moderator:read:chatters. Reconecta tu cuenta en Configuración para importar la lista completa.".to_string()
            } else {
                e
            }
        })?;
        Ok(resp
            .get("data")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub fn send_announcement(&self, message: &str, color: &str) -> Result<Value, String> {
        let (_, _, uid) = self.helix_creds()?;
        let clean: String = message.replace(['\r', '\n'], " ").trim().chars().take(500).collect();
        if clean.is_empty() {
            return Err("El texto del anuncio está vacío.".to_string());
        }
        let valid_color = match color.trim().to_ascii_lowercase().as_str() {
            "blue" | "green" | "orange" | "purple" | "primary" => color.trim().to_ascii_lowercase(),
            _ => "primary".to_string(),
        };
        let url = format!(
            "https://api.twitch.tv/helix/chat/announcements?broadcaster_id={uid}&moderator_id={uid}"
        );
        let body = json!({ "message": clean, "color": valid_color });
        self.helix_call("POST", &url, Some(&body))
    }

    pub fn get_channel_info(&self) -> Result<Value, String> {
        let (_, _, uid) = self.helix_creds()?;
        let ch_res = self.helix_call(
            "GET",
            &format!("https://api.twitch.tv/helix/channels?broadcaster_id={uid}"),
            None,
        )?;
        let channel = ch_res
            .get("data")
            .and_then(|d| d.get(0))
            .cloned()
            .unwrap_or_else(|| json!({}));

        let cs_res = self
            .helix_call(
                "GET",
                &format!("https://api.twitch.tv/helix/chat/settings?broadcaster_id={uid}&moderator_id={uid}"),
                None,
            )
            .unwrap_or_else(|_| json!({ "data": [] }));

        let game_id = channel.get("game_id").and_then(|v| v.as_str()).unwrap_or("");
        let mut game_box_art = String::new();
        if !game_id.is_empty() && game_id != "0" {
            if let Ok(g_res) = self.helix_call(
                "GET",
                &format!("https://api.twitch.tv/helix/games?id={}", percent_encode(game_id)),
                None,
            ) {
                if let Some(url) = g_res
                    .get("data")
                    .and_then(|d| d.get(0))
                    .and_then(|g| g.get("box_art_url"))
                    .and_then(|v| v.as_str())
                {
                    game_box_art = url.replace("{width}x{height}", "72x96");
                }
            }
        }

        let ccl_data = {
            let cached = self.ccl_cache.lock().ok().and_then(|g| g.clone());
            if let Some(c) = cached {
                c
            } else {
                let fetched = self
                    .helix_call(
                        "GET",
                        "https://api.twitch.tv/helix/content_classification_labels?locale=es-ES",
                        None,
                    )
                    .ok()
                    .and_then(|v| v.get("data").cloned())
                    .filter(|d| d.as_array().map(|a| !a.is_empty()).unwrap_or(false));
                if let Some(ref d) = fetched {
                    if let Ok(mut g) = self.ccl_cache.lock() {
                        *g = Some(d.clone());
                    }
                }
                fetched.unwrap_or_else(|| json!([]))
            }
        };

        let stream_res = self
            .helix_call(
                "GET",
                &format!("https://api.twitch.tv/helix/streams?user_id={uid}"),
                None,
            )
            .unwrap_or_else(|_| json!({ "data": [] }));

        Ok(json!({
            "ok": true,
            "channel": channel,
            "gameBoxArtUrl": game_box_art,
            "cclCatalog": ccl_data,
            "stream": stream_res.get("data").and_then(|d| d.get(0)).cloned().unwrap_or(Value::Null),
            "chatSettings": cs_res.get("data").and_then(|d| d.get(0)).cloned().unwrap_or_else(|| json!({}))
        }))
    }

    pub fn search_categories(&self, query: &str) -> Result<Value, String> {
        let _ = self.helix_creds()?;
        let trimmed = query.trim();
        let url = if trimmed.is_empty() {
            "https://api.twitch.tv/helix/games/top?first=12".to_string()
        } else {
            format!(
                "https://api.twitch.tv/helix/search/categories?query={}&first=12",
                percent_encode(trimmed)
            )
        };
        let res = self.helix_call("GET", &url, None)?;
        let categories: Vec<Value> = res
            .get("data")
            .and_then(|d| d.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let box_art = item
                            .get("box_art_url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .replace("{width}x{height}", "52x72");
                        json!({
                            "id": id,
                            "name": name,
                            "box_art_url": box_art
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(json!({ "ok": true, "categories": categories }))
    }

    pub fn update_channel_info(&self, body: &Value) -> Result<Value, String> {
        let (_, _, uid) = self.helix_creds()?;
        let mut payload = serde_json::Map::new();

        if let Some(t) = body.get("title").and_then(|v| v.as_str()) {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                let capped: String = trimmed.chars().take(140).collect();
                payload.insert("title".to_string(), Value::String(capped));
            }
        }

        let mut resolved_game_name = None;
        if let Some(gid_val) = body.get("game_id").and_then(|v| v.as_str()) {
            let gid = gid_val.trim();
            if gid.is_empty() || gid == "0" {
                payload.insert("game_id".to_string(), Value::String(String::new()));
            } else {
                payload.insert("game_id".to_string(), Value::String(gid.to_string()));
            }
        } else if let Some(g) = body.get("game").and_then(|v| v.as_str()) {
            let trimmed = g.trim();
            if !trimmed.is_empty() {
                let search_url = format!(
                    "https://api.twitch.tv/helix/search/categories?query={}&first=1",
                    percent_encode(trimmed)
                );
                let cat = self.helix_call("GET", &search_url, None)?;
                if let Some(first) = cat.get("data").and_then(|d| d.get(0)) {
                    if let Some(gid) = first.get("id").and_then(|v| v.as_str()) {
                        payload.insert("game_id".to_string(), Value::String(gid.to_string()));
                        resolved_game_name =
                            first.get("name").and_then(|v| v.as_str()).map(|s| s.to_string());
                    }
                } else {
                    return Err(format!("No se encontró la categoría '{trimmed}' en Twitch."));
                }
            }
        }

        if let Some(lang) = body.get("broadcaster_language").and_then(|v| v.as_str()) {
            let clean_lang = lang.trim().to_ascii_lowercase();
            if !clean_lang.is_empty() {
                payload.insert("broadcaster_language".to_string(), Value::String(clean_lang));
            }
        }

        if let Some(tags_arr) = body.get("tags").and_then(|v| v.as_array()) {
            let clean_tags: Vec<Value> = sanitize_twitch_tags(tags_arr)
                .into_iter()
                .map(Value::String)
                .collect();
            payload.insert("tags".to_string(), Value::Array(clean_tags));
        }

        if let Some(ccl_arr) = body
            .get("content_classification_labels")
            .and_then(|v| v.as_array())
        {
            payload.insert(
                "content_classification_labels".to_string(),
                Value::Array(build_ccl_patch_array(ccl_arr)),
            );
        }

        if let Some(branded) = body.get("is_branded_content").and_then(|v| v.as_bool()) {
            payload.insert("is_branded_content".to_string(), Value::Bool(branded));
        }

        if payload.is_empty() {
            return Err("No hay cambios para actualizar en el canal.".to_string());
        }

        let url = format!("https://api.twitch.tv/helix/channels?broadcaster_id={uid}");
        self.helix_call("PATCH", &url, Some(&Value::Object(payload)))?;

        if let Ok(mut updated) = self.get_channel_info() {
            if let Some(obj) = updated.as_object_mut() {
                if let Some(gn) = resolved_game_name {
                    obj.insert("gameName".to_string(), Value::String(gn));
                } else if let Some(gn) = obj
                    .get("channel")
                    .and_then(|c| c.get("game_name"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                {
                    obj.insert("gameName".to_string(), Value::String(gn));
                }
            }
            return Ok(updated);
        }

        Ok(json!({ "ok": true, "gameName": resolved_game_name }))
    }

    pub fn update_chat_settings(&self, patch: &Value) -> Result<Value, String> {
        let (_, _, uid) = self.helix_creds()?;
        let url = format!(
            "https://api.twitch.tv/helix/chat/settings?broadcaster_id={uid}&moderator_id={uid}"
        );
        self.helix_call("PATCH", &url, Some(patch))
    }

    pub fn clear_chat(&self) -> Result<(), String> {
        let (_, _, uid) = self.helix_creds()?;
        let url = format!(
            "https://api.twitch.tv/helix/moderation/chat?broadcaster_id={uid}&moderator_id={uid}"
        );
        let _ = self.helix_call("DELETE", &url, None)?;
        Ok(())
    }

    pub fn send_shoutout(&self, target_login: &str) -> Result<Value, String> {
        let (_, _, uid) = self.helix_creds()?;
        let clean = target_login.trim().trim_start_matches('@').to_ascii_lowercase();
        if clean.is_empty() {
            return Err("Ingresa el usuario para hacer Shoutout.".to_string());
        }
        let user_url = format!(
            "https://api.twitch.tv/helix/users?login={}",
            percent_encode(&clean)
        );
        let users = self.helix_call("GET", &user_url, None)?;
        let to_id = users
            .get("data")
            .and_then(|d| d.get(0))
            .and_then(|u| u.get("id"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("No se encontró el usuario '@{clean}' en Twitch."))?;

        let so_url = format!(
            "https://api.twitch.tv/helix/chat/shoutouts?from_broadcaster_id={uid}&to_broadcaster_id={to_id}&moderator_id={uid}"
        );
        self.helix_call("POST", &so_url, None)
    }

    pub fn create_stream_marker(&self, description: &str) -> Result<Value, String> {
        let (_, _, uid) = self.helix_creds()?;
        let desc: String = description.trim().chars().take(140).collect();
        let body = json!({ "user_id": uid, "description": desc });
        self.helix_call("POST", "https://api.twitch.tv/helix/streams/markers", Some(&body))
    }

    pub fn hydrate_latest_from_helix(&self) {
        let comp = self.state.companion_snapshot();
        let client_id = comp
            .get("twitchAuth")
            .and_then(|a| a.get("clientId"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let token = comp
            .get("twitchAuth")
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let user_id = comp
            .get("twitchAuth")
            .and_then(|a| a.get("userId"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if client_id.is_empty() || token.is_empty() || user_id.is_empty() {
            return;
        }

        let bearer = format!("Bearer {token}");
        let headers = [("Client-Id", client_id), ("Authorization", bearer.as_str())];

        let mut patch = serde_json::Map::new();
        if let Ok(r) = http_request(
            "GET",
            &format!("https://api.twitch.tv/helix/channels/followers?broadcaster_id={user_id}&first=1"),
            &headers,
            None,
            8000,
        ) {
            if r.status >= 200 && r.status < 300 {
                if let Ok(data) = serde_json::from_slice::<Value>(&r.body) {
                    if let Some(name) = data
                        .get("data")
                        .and_then(|d| d.get(0))
                        .and_then(|f| f.get("user_name"))
                        .and_then(|v| v.as_str())
                    {
                        patch.insert("latestFollower".to_string(), Value::String(name.to_string()));
                    }
                    if let Some(total) = data.get("total").and_then(|v| v.as_i64()) {
                        patch.insert("followGoal".to_string(), json!({ "current": total }));
                    }
                }
            }
        }

        if let Ok(r) = http_request(
            "GET",
            &format!("https://api.twitch.tv/helix/subscriptions?broadcaster_id={user_id}&first=1"),
            &headers,
            None,
            8000,
        ) {
            if r.status >= 200 && r.status < 300 {
                if let Ok(data) = serde_json::from_slice::<Value>(&r.body) {
                    if let Some(name) = data
                        .get("data")
                        .and_then(|d| d.get(0))
                        .and_then(|s| s.get("user_name"))
                        .and_then(|v| v.as_str())
                    {
                        patch.insert("latestSubscriber".to_string(), Value::String(name.to_string()));
                    }
                }
            }
        }

        if !patch.is_empty() {
            self.state.update_companion(&Value::Object(patch));
        }

        let labels = self.state.labels_payload();
        self.state.ws_hub.broadcast("label:update", labels);
    }

    fn connect_loop(&self, initial_url: &str, my_gen: u64) {
        let mut target_url = initial_url.to_string();
        let mut is_reconnect = false;
        while !self.state.is_shutdown()
            && self.session_gen.load(Ordering::SeqCst) == my_gen
            && self.state.twitch_enabled()
        {
            let comp = self.state.companion_snapshot();
            let client_id = comp
                .get("twitchAuth")
                .and_then(|a| a.get("clientId"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let token = comp
                .get("twitchAuth")
                .and_then(|a| a.get("accessToken"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let user_id = comp
                .get("twitchAuth")
                .and_then(|a| a.get("userId"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            if client_id.is_empty() || token.is_empty() || user_id.is_empty() {
                break;
            }

            let mut reconnect_url: Option<String> = None;
            let mut auth_revoked = false;
            if let Ok(ws) = WinHttpWebSocket::connect_with_recv_timeout(&target_url, 30_000) {
                let ws = Arc::new(ws);
                if self.session_gen.load(Ordering::SeqCst) != my_gen {
                    ws.close();
                    break;
                }
                if let Ok(mut g) = self.active_ws.lock() {
                    *g = Some(Arc::clone(&ws));
                }

                while !self.state.is_shutdown() && self.session_gen.load(Ordering::SeqCst) == my_gen {
                    match ws.recv_text() {
                        Ok(Some(text)) => {
                            if let Ok(msg) = serde_json::from_str::<Value>(&text) {
                                let msg_type = msg
                                    .get("metadata")
                                    .and_then(|m| m.get("message_type"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                match msg_type {
                                    "session_welcome" => {
                                        if let Some(sid) = msg
                                            .get("payload")
                                            .and_then(|p| p.get("session"))
                                            .and_then(|s| s.get("id"))
                                            .and_then(|v| v.as_str())
                                        {
                                            let subs_ok = if is_reconnect {
                                                true
                                            } else {
                                                self.register_subscriptions(
                                                    &client_id, &token, &user_id, sid,
                                                )
                                            };
                                            if subs_ok {
                                                self.state.update_runtime_status(|st| {
                                                    st.eventsub_connected = true;
                                                });
                                            } else {
                                                auth_revoked = true;
                                                break;
                                            }
                                        }
                                    }
                                    "session_reconnect" => {
                                        if let Some(r_url) = msg
                                            .get("payload")
                                            .and_then(|p| p.get("session"))
                                            .and_then(|s| s.get("reconnect_url"))
                                            .and_then(|v| v.as_str())
                                        {
                                            reconnect_url = Some(r_url.to_string());
                                            break;
                                        }
                                    }
                                    "notification" => {
                                        let sub_type = msg
                                            .get("metadata")
                                            .and_then(|m| m.get("subscription_type"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        let ev = msg
                                            .get("payload")
                                            .and_then(|p| p.get("event"))
                                            .cloned()
                                            .unwrap_or_else(|| json!({}));
                                        self.handle_notification(sub_type, &ev);
                                    }
                                    "revocation" => {
                                        auth_revoked = true;
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }

                if let Ok(mut g) = self.active_ws.lock() {
                    if let Some(cur) = g.as_ref() {
                        if Arc::ptr_eq(cur, &ws) {
                            *g = None;
                        }
                    }
                }
                if self.session_gen.load(Ordering::SeqCst) == my_gen {
                    self.state
                        .update_runtime_status(|st| st.eventsub_connected = false);
                }
            }

            if self.state.is_shutdown()
                || self.session_gen.load(Ordering::SeqCst) != my_gen
                || auth_revoked
            {
                break;
            }
            if let Some(next_url) = reconnect_url {
                target_url = next_url;
                is_reconnect = true;
            } else {
                target_url = "wss://eventsub.wss.twitch.tv/ws".to_string();
                is_reconnect = false;
                for _ in 0..24 {
                    if self.state.is_shutdown()
                        || self.session_gen.load(Ordering::SeqCst) != my_gen
                    {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
    }

    fn register_subscriptions(
        &self,
        client_id: &str,
        token: &str,
        user_id: &str,
        session_id: &str,
    ) -> bool {
        let bearer = format!("Bearer {token}");
        let headers = [
            ("Client-Id", client_id),
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
        ];

        let subs = [
            json!({ "type": "channel.follow", "version": "2", "condition": { "broadcaster_user_id": user_id, "moderator_user_id": user_id } }),
            json!({ "type": "channel.subscribe", "version": "1", "condition": { "broadcaster_user_id": user_id } }),
            json!({ "type": "channel.subscription.gift", "version": "1", "condition": { "broadcaster_user_id": user_id } }),
            json!({ "type": "channel.subscription.message", "version": "1", "condition": { "broadcaster_user_id": user_id } }),
            json!({ "type": "channel.cheer", "version": "1", "condition": { "broadcaster_user_id": user_id } }),
            json!({ "type": "channel.raid", "version": "1", "condition": { "to_broadcaster_user_id": user_id } }),
            json!({ "type": "channel.channel_points_custom_reward_redemption.add", "version": "1", "condition": { "broadcaster_user_id": user_id } }),
        ];

        let mut any_ok = false;
        let mut unauthorized = false;
        for mut sub in subs {
            if let Some(obj) = sub.as_object_mut() {
                obj.insert(
                    "transport".to_string(),
                    json!({ "method": "websocket", "session_id": session_id }),
                );
            }
            let body = sub.to_string();
            if let Ok(r) = http_request(
                "POST",
                "https://api.twitch.tv/helix/eventsub/subscriptions",
                &headers,
                Some(body.as_bytes()),
                8000,
            ) {
                if r.status == 401 {
                    unauthorized = true;
                    break;
                }
                if r.status >= 200 && r.status < 300 {
                    any_ok = true;
                }
            }
        }
        if unauthorized && !any_ok {
            return false;
        }
        true
    }

    fn handle_notification(&self, sub_type: &str, ev: &Value) {
        let user = ev
            .get("user_name")
            .or_else(|| ev.get("user_login"))
            .and_then(|v| v.as_str())
            .unwrap_or("Alguien");

        match sub_type {
            "channel.follow" => {
                self.state.dispatch_alert(
                    json!({
                        "type": "follow",
                        "platform": "twitch",
                        "user": user,
                        "message": ""
                    }),
                    true,
                );
            }
            "channel.subscribe" => {
                if ev.get("is_gift").and_then(|v| v.as_bool()).unwrap_or(false) {
                    return;
                }
                let tier = match ev.get("tier").and_then(|v| v.as_str()).unwrap_or("1000") {
                    "2000" => "Tier 2",
                    "3000" => "Tier 3",
                    _ => "Tier 1",
                };
                self.state.dispatch_alert(
                    json!({
                        "type": "sub",
                        "platform": "twitch",
                        "user": user,
                        "tier": tier,
                        "months": 1,
                        "message": ""
                    }),
                    true,
                );
            }
            "channel.subscription.message" => {
                let tier = match ev.get("tier").and_then(|v| v.as_str()).unwrap_or("1000") {
                    "2000" => "Tier 2",
                    "3000" => "Tier 3",
                    _ => "Tier 1",
                };
                let months = ev
                    .get("cumulative_months")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                let msg = ev
                    .get("message")
                    .and_then(|m| m.get("text"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                self.state.dispatch_alert(
                    json!({
                        "type": "resub",
                        "platform": "twitch",
                        "user": user,
                        "tier": tier,
                        "months": months,
                        "message": msg
                    }),
                    true,
                );
            }
            "channel.subscription.gift" => {
                let gifter = if ev.get("is_anonymous").and_then(|v| v.as_bool()).unwrap_or(false) {
                    "Anónimo"
                } else {
                    user
                };
                let total = ev.get("total").and_then(|v| v.as_u64()).unwrap_or(1);
                self.state.dispatch_alert(
                    json!({
                        "type": "giftsub",
                        "platform": "twitch",
                        "user": gifter,
                        "count": total,
                        "message": ""
                    }),
                    true,
                );
            }
            "channel.cheer" => {
                let cheerer = if ev.get("is_anonymous").and_then(|v| v.as_bool()).unwrap_or(false) {
                    "Anónimo"
                } else {
                    user
                };
                let bits = ev.get("bits").and_then(|v| v.as_u64()).unwrap_or(100);
                let msg = ev
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                self.state.dispatch_alert(
                    json!({
                        "type": "cheer",
                        "platform": "twitch",
                        "user": cheerer,
                        "bits": bits,
                        "amountDisplay": format!("{bits} Bits"),
                        "message": msg
                    }),
                    true,
                );
            }
            "channel.raid" => {
                let raider = ev
                    .get("from_broadcaster_user_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Un Streamer");
                let viewers = ev.get("viewers").and_then(|v| v.as_u64()).unwrap_or(1);
                self.state.dispatch_alert(
                    json!({
                        "type": "raid",
                        "platform": "twitch",
                        "user": raider,
                        "viewers": viewers,
                        "message": ""
                    }),
                    true,
                );
            }
            "channel.channel_points_custom_reward_redemption.add" => {
                let reward = ev
                    .get("reward")
                    .and_then(|r| r.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Recompensa");
                let cost = ev
                    .get("reward")
                    .and_then(|r| r.get("cost"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let msg = ev
                    .get("user_input")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                self.state.dispatch_alert(
                    json!({
                        "type": "redemption",
                        "platform": "twitch",
                        "user": user,
                        "rewardTitle": reward,
                        "cost": cost,
                        "message": msg
                    }),
                    true,
                );
                if let Some(reply) = self.community.on_channel_point_redemption(&user, reward) {
                    let _ = self.send_helix_chat_message(&reply);
                }
            }
            _ => {}
        }
    }
}

const EDITABLE_CCL_IDS: [&str; 6] = [
    "DebatedSocialIssuesAndPolitics",
    "DrugsIntoxication",
    "Gambling",
    "ProfanityVulgarity",
    "SexualThemes",
    "ViolentGraphic",
];

fn sanitize_twitch_tags(raw: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = Vec::<String>::new();
    for v in raw {
        if out.len() >= 10 {
            break;
        }
        let Some(s) = v.as_str() else { continue };
        let clean: String = s
            .chars()
            .filter(|c| c.is_alphanumeric())
            .take(25)
            .collect();
        if clean.is_empty() {
            continue;
        }
        let lower = clean.to_lowercase();
        if seen.contains(&lower) {
            continue;
        }
        seen.push(lower);
        out.push(clean);
    }
    out
}

fn build_ccl_patch_array(raw: &[Value]) -> Vec<Value> {
    let mut enabled_ids = Vec::<String>::new();
    for item in raw {
        if let Some(s) = item.as_str() {
            if EDITABLE_CCL_IDS.contains(&s) && !enabled_ids.contains(&s.to_string()) {
                enabled_ids.push(s.to_string());
            }
        } else if let Some(obj) = item.as_object() {
            let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let is_enabled = obj
                .get("is_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_enabled && EDITABLE_CCL_IDS.contains(&id) && !enabled_ids.contains(&id.to_string())
            {
                enabled_ids.push(id.to_string());
            }
        }
    }

    EDITABLE_CCL_IDS
        .iter()
        .map(|id| {
            json!({
                "id": *id,
                "is_enabled": enabled_ids.iter().any(|e| e == id)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_twitch_scopes_non_empty() {
        for req in [
            "moderator:read:followers",
            "channel:read:subscriptions",
            "chat:read",
            "chat:edit",
            "channel:manage:broadcast",
            "moderator:manage:announcements",
            "moderator:manage:chat_settings",
            "moderator:manage:shoutouts",
        ] {
            assert!(TWITCH_SCOPES.split_whitespace().any(|s| s == req));
        }
    }

    #[test]
    fn test_sanitize_twitch_tags() {
        let input = vec![
            json!("  Comfy!  "),
            json!("comfy"),
            json!("Latino América 123"),
            json!("Español"),
            json!("a_very_long_tag_exceeding_twenty_five_chars"),
            json!("   !!!   "),
            json!("t1"),
            json!("t2"),
            json!("t3"),
            json!("t4"),
            json!("t5"),
            json!("t6"),
            json!("t7"),
            json!("t8"),
        ];
        let cleaned = sanitize_twitch_tags(&input);
        assert_eq!(cleaned.len(), 10);
        assert_eq!(cleaned[0], "Comfy");
        assert_eq!(cleaned[1], "LatinoAmérica123");
        assert_eq!(cleaned[2], "Español");
        assert_eq!(cleaned[3].chars().count(), 25);
        assert_eq!(cleaned[9], "t6");
    }

    #[test]
    fn test_build_ccl_patch_array() {
        let input = vec![json!("ProfanityVulgarity"), json!("MatureGame"), json!({ "id": "Gambling", "is_enabled": true })];
        let patch = build_ccl_patch_array(&input);
        assert_eq!(patch.len(), 6);
        assert!(!patch.iter().any(|x| x.get("id").and_then(|v| v.as_str()) == Some("MatureGame")));
        let prof = patch.iter().find(|x| x["id"] == "ProfanityVulgarity").unwrap();
        let gamb = patch.iter().find(|x| x["id"] == "Gambling").unwrap();
        let sex = patch.iter().find(|x| x["id"] == "SexualThemes").unwrap();
        assert_eq!(prof["is_enabled"], json!(true));
        assert_eq!(gamb["is_enabled"], json!(true));
        assert_eq!(sex["is_enabled"], json!(false));
    }
}

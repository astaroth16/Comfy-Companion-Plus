use crate::chat_router::{ChatRouter, IncomingChatMsg, PlatformChatSender};
use crate::crypto_util::{
    generate_pkce_pair, parse_query, percent_encode, random_token_base64url,
};
use crate::emotes::EmoteEngine;
use crate::state::{now_unix_ms, AppState};
use crate::winhttp_client::http_request;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const YOUTUBE_SCOPES: &str =
    "https://www.googleapis.com/auth/youtube https://www.googleapis.com/auth/youtube.force-ssl";
const YT_OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const YT_OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const YT_OAUTH_REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
const YT_API_BASE: &str = "https://www.googleapis.com/youtube/v3";
const YT_BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const YT_COLORS: [&str; 6] = [
    "#ff0033", "#ff6b6b", "#ffb800", "#00f0ff", "#a855f7", "#38bdf8",
];

pub fn youtube_categories() -> Value {
    json!([
        { "id": "20", "name": "Videojuegos (Gaming)" },
        { "id": "24", "name": "Entretenimiento" },
        { "id": "22", "name": "Personas y blogs" },
        { "id": "10", "name": "Música" },
        { "id": "28", "name": "Ciencia y tecnología" },
        { "id": "27", "name": "Educación" },
        { "id": "23", "name": "Comedia" },
        { "id": "26", "name": "Guías y estilo" },
        { "id": "17", "name": "Deportes" },
        { "id": "25", "name": "Noticias y política" }
    ])
}

fn is_valid_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn parse_youtube_video_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_valid_video_id(trimmed) {
        return Some(trimmed.to_string());
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let (base, query_str) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };
    if let Some(q) = query_str {
        let params = parse_query(q);
        if let Some(v) = params.get("v") {
            let cand = v.trim();
            if is_valid_video_id(cand) {
                return Some(cand.to_string());
            }
        }
    }
    for marker in ["youtu.be/", "/live/", "/shorts/", "/embed/", "/v/"] {
        if let Some(pos) = base.find(marker) {
            let rest = &base[pos + marker.len()..];
            let seg = rest.split('/').next().unwrap_or("").trim();
            if is_valid_video_id(seg) {
                return Some(seg.to_string());
            }
        }
    }
    None
}

pub fn parse_youtube_handle_or_channel(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let no_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag).trim_matches('/');

    if no_query.starts_with("UC") && no_query.len() >= 20 && !no_query.contains('/') {
        return Some(format!("channel/{no_query}"));
    }
    if no_query.starts_with('@') && !no_query.contains('/') {
        return Some(no_query.to_string());
    }

    let path = if let Some(idx) = no_query.find("youtube.com/") {
        &no_query[idx + "youtube.com/".len()..]
    } else if let Some(idx) = no_query.find("youtu.be/") {
        &no_query[idx + "youtu.be/".len()..]
    } else {
        no_query
    };

    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let first = parts.next()?;
    if first.starts_with('@') {
        return Some(first.to_string());
    }
    if first.eq_ignore_ascii_case("channel") {
        let cid = parts.next()?;
        return Some(format!("channel/{cid}"));
    }
    if first.eq_ignore_ascii_case("c") || first.eq_ignore_ascii_case("user") {
        let name = parts.next()?;
        return Some(format!("{}/{}", first.to_ascii_lowercase(), name));
    }
    if first.starts_with("UC") && first.len() >= 20 {
        return Some(format!("channel/{first}"));
    }
    if first.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
        return Some(format!("@{first}"));
    }
    None
}

pub struct YouTubeClient {
    state: Arc<AppState>,
    emotes: Arc<EmoteEngine>,
    chat_router: Arc<ChatRouter>,
    reconnect_now: AtomicBool,
    refresh_lock: Mutex<()>,
    active_live_chat_id: Mutex<String>,
    active_video_id: Mutex<String>,
    pkce_states: Mutex<HashMap<String, (String, String, String, u64)>>,
}

impl YouTubeClient {
    pub fn new(
        state: Arc<AppState>,
        emotes: Arc<EmoteEngine>,
        chat_router: Arc<ChatRouter>,
    ) -> Self {
        Self {
            state,
            emotes,
            chat_router,
            reconnect_now: AtomicBool::new(false),
            refresh_lock: Mutex::new(()),
            active_live_chat_id: Mutex::new(String::new()),
            active_video_id: Mutex::new(String::new()),
            pkce_states: Mutex::new(HashMap::new()),
        }
    }

    pub fn spawn(self: &Arc<Self>) {
        let yt = Arc::clone(self);
        std::thread::Builder::new()
            .name("youtube-live".to_string())
            .spawn(move || yt.run_loop())
            .ok();
    }

    pub fn reconnect(&self) {
        self.reconnect_now.store(true, Ordering::Release);
    }

    fn is_enabled(&self) -> bool {
        self.state
            .companion_snapshot()
            .pointer("/youtubeConfig/enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn sync_auth_flag(&self) {
        let has_token = self
            .state
            .companion_snapshot()
            .pointer("/youtubeAuth/accessToken")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        self.state.update_runtime_status(|st| {
            st.youtube_authenticated = has_token;
        });
    }

    // ==================== GOOGLE OAUTH 2.0 + PKCE ====================
    pub fn build_oauth_authorize_url(
        &self,
        client_id: &str,
        client_secret: &str,
        redirect_uri: &str,
    ) -> Result<Value, String> {
        let comp = self.state.companion_snapshot();
        let saved_id = comp
            .pointer("/youtubeAuth/clientId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let clean_id = if !client_id.trim().is_empty() {
            client_id.trim().to_string()
        } else {
            saved_id
        };
        if clean_id.is_empty() {
            return Err("Ingresá tu Client ID de Google Cloud Console primero.".to_string());
        }

        let mut auth_patch = Map::new();
        auth_patch.insert("clientId".to_string(), Value::String(clean_id.clone()));
        let sec = client_secret.trim();
        if !sec.is_empty() && sec != "***configured***" {
            auth_patch.insert("clientSecret".to_string(), Value::String(sec.to_string()));
        }
        self.state
            .update_companion(&json!({ "youtubeAuth": Value::Object(auth_patch) }));

        let clean_redirect = if redirect_uri.trim().is_empty() {
            format!(
                "http://127.0.0.1:{}/auth/youtube/callback",
                self.state.bound_port()
            )
        } else {
            redirect_uri.trim().to_string()
        };

        let (verifier, challenge) = generate_pkce_pair();
        let state_param = random_token_base64url(24);
        let now = now_unix_ms();

        if let Ok(mut map) = self.pkce_states.lock() {
            map.retain(|_, v| now.saturating_sub(v.3) < 15 * 60 * 1000);
            map.insert(
                state_param.clone(),
                (verifier, clean_id.clone(), clean_redirect.clone(), now),
            );
        }

        let url = format!(
            "{YT_OAUTH_AUTH_URL}?response_type=code&client_id={}&redirect_uri={}&scope={}&access_type=offline&prompt=consent&code_challenge={}&code_challenge_method=S256&state={}",
            percent_encode(&clean_id),
            percent_encode(&clean_redirect),
            percent_encode(YOUTUBE_SCOPES),
            percent_encode(&challenge),
            percent_encode(&state_param)
        );
        Ok(json!({ "ok": true, "url": url, "redirectUri": clean_redirect }))
    }

    pub fn exchange_oauth_code(&self, code: &str, state_param: &str) -> Result<Value, String> {
        let clean_code = code.trim();
        let clean_state = state_param.trim();
        if clean_code.is_empty() || clean_state.is_empty() {
            return Err("Falta el código o estado OAuth de Google/YouTube.".to_string());
        }

        let (verifier, client_id, redirect_uri, _) = self
            .pkce_states
            .lock()
            .ok()
            .and_then(|mut map| map.remove(clean_state))
            .ok_or_else(|| "Estado OAuth de YouTube inválido o expirado.".to_string())?;

        let comp = self.state.companion_snapshot();
        let client_secret = comp
            .pointer("/youtubeAuth/clientSecret")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let old_refresh = comp
            .pointer("/youtubeAuth/refreshToken")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let mut form = format!(
            "grant_type=authorization_code&client_id={}&redirect_uri={}&code={}&code_verifier={}",
            percent_encode(&client_id),
            percent_encode(&redirect_uri),
            percent_encode(clean_code),
            percent_encode(&verifier)
        );
        if !client_secret.is_empty() {
            form.push_str(&format!("&client_secret={}", percent_encode(&client_secret)));
        }

        let resp = http_request(
            "POST",
            YT_OAUTH_TOKEN_URL,
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(form.as_bytes()),
            12_000,
        )?;
        let data: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
        if resp.status < 200 || resp.status >= 300 {
            let msg = data
                .get("error_description")
                .or_else(|| data.get("error"))
                .and_then(|v| v.as_str())
                .unwrap_or("Error intercambiando código OAuth de YouTube");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }

        let access_token = data
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if access_token.is_empty() {
            return Err("Google no devolvió access_token.".to_string());
        }
        let refresh_token = data
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(old_refresh);
        let expires_in = data
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600);
        let expires_at_ms = now_unix_ms().saturating_add(expires_in.saturating_mul(1000));
        let scopes: Vec<Value> = data
            .get("scope")
            .and_then(|v| v.as_str())
            .map(|s| s.split_whitespace().map(|p| Value::String(p.to_string())).collect())
            .unwrap_or_default();

        self.state.update_companion(&json!({
            "youtubeAuth": {
                "accessToken": access_token,
                "refreshToken": refresh_token,
                "expiresAtMs": expires_at_ms,
                "scopes": scopes
            }
        }));

        let info = self.hydrate_authenticated_channel(&access_token)?;
        self.sync_auth_flag();
        self.reconnect();
        Ok(info)
    }

    pub fn save_direct_token(
        &self,
        access_token: &str,
        refresh_token: &str,
    ) -> Result<Value, String> {
        let clean_tok = access_token
            .trim()
            .trim_start_matches("Bearer ")
            .trim_start_matches("bearer ")
            .to_string();
        if clean_tok.is_empty() {
            return Err("El Access Token de YouTube está vacío.".to_string());
        }

        let info = self.hydrate_authenticated_channel(&clean_tok)?;
        let mut patch = Map::new();
        patch.insert("accessToken".to_string(), Value::String(clean_tok));
        let rt = refresh_token.trim();
        if !rt.is_empty() && rt != "***configured***" {
            patch.insert("refreshToken".to_string(), Value::String(rt.to_string()));
        }
        patch.insert("expiresAtMs".to_string(), Value::from(0u64));
        self.state
            .update_companion(&json!({ "youtubeAuth": Value::Object(patch) }));
        self.sync_auth_flag();
        self.reconnect();
        Ok(info)
    }

    fn hydrate_authenticated_channel(&self, token: &str) -> Result<Value, String> {
        let bearer = format!("Bearer {token}");
        let resp = http_request(
            "GET",
            &format!("{YT_API_BASE}/channels?part=snippet&mine=true"),
            &[("Authorization", &bearer), ("Accept", "application/json")],
            None,
            10_000,
        )?;
        let val: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
        if resp.status < 200 || resp.status >= 300 {
            let msg = val
                .pointer("/error/message")
                .and_then(|v| v.as_str())
                .unwrap_or("Token de YouTube inválido o expirado");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }

        let ch = val
            .get("items")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let channel_id = ch
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let channel_title = ch
            .pointer("/snippet/title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let custom_url = ch
            .pointer("/snippet/customUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut cfg_patch = Map::new();
        cfg_patch.insert("enabled".to_string(), Value::Bool(true));
        if !channel_id.is_empty() {
            cfg_patch.insert("channelId".to_string(), Value::String(channel_id.clone()));
        }
        if !custom_url.is_empty() {
            cfg_patch.insert("channelHandle".to_string(), Value::String(custom_url.clone()));
        }

        self.state.update_companion(&json!({
            "youtubeAuth": {
                "channelId": channel_id,
                "channelTitle": channel_title
            },
            "youtubeConfig": Value::Object(cfg_patch)
        }));

        Ok(json!({
            "channelId": channel_id,
            "channelTitle": channel_title,
            "customUrl": custom_url
        }))
    }

    #[allow(dead_code)]
    pub fn ensure_valid_access_token(&self) -> Result<String, String> {
        let _guard = self
            .refresh_lock
            .lock()
            .map_err(|_| "Lock refresh YouTube error".to_string())?;
        self.ensure_valid_access_token_locked(false)
    }

    fn ensure_valid_access_token_locked(&self, force_refresh: bool) -> Result<String, String> {
        let comp = self.state.companion_snapshot();
        let auth = comp.get("youtubeAuth");
        let access_token = auth
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if access_token.is_empty() {
            return Err("Primero conecta tu cuenta de Google/YouTube.".to_string());
        }
        let refresh_token = auth
            .and_then(|a| a.get("refreshToken"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let expires_at_ms = auth
            .and_then(|a| a.get("expiresAtMs"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let client_id = auth
            .and_then(|a| a.get("clientId"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let client_secret = auth
            .and_then(|a| a.get("clientSecret"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let needs_refresh = force_refresh
            || (expires_at_ms > 0 && now_unix_ms().saturating_add(120_000) >= expires_at_ms);
        if !needs_refresh || refresh_token.is_empty() || client_id.is_empty() {
            return Ok(access_token);
        }

        let mut form = format!(
            "grant_type=refresh_token&client_id={}&refresh_token={}",
            percent_encode(&client_id),
            percent_encode(&refresh_token)
        );
        if !client_secret.is_empty() {
            form.push_str(&format!("&client_secret={}", percent_encode(&client_secret)));
        }
        let resp = http_request(
            "POST",
            YT_OAUTH_TOKEN_URL,
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(form.as_bytes()),
            12_000,
        )?;
        let data: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
        if resp.status < 200 || resp.status >= 300 {
            let msg = data
                .get("error_description")
                .or_else(|| data.get("error"))
                .and_then(|v| v.as_str())
                .unwrap_or("Error renovando token de YouTube");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }

        let new_access = data
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if new_access.is_empty() {
            return Err("Google no devolvió access_token al renovar.".to_string());
        }
        let new_refresh = data
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(refresh_token);
        let expires_in = data
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600);
        let new_expires_at = now_unix_ms().saturating_add(expires_in.saturating_mul(1000));

        self.state.update_companion(&json!({
            "youtubeAuth": {
                "accessToken": new_access,
                "refreshToken": new_refresh,
                "expiresAtMs": new_expires_at
            }
        }));
        Ok(new_access)
    }

    pub fn disconnect_auth(&self) {
        let token = self
            .state
            .companion_snapshot()
            .pointer("/youtubeAuth/accessToken")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !token.is_empty() {
            let body = format!("token={}", percent_encode(&token));
            let _ = http_request(
                "POST",
                YT_OAUTH_REVOKE_URL,
                &[("Content-Type", "application/x-www-form-urlencoded")],
                Some(body.as_bytes()),
                5_000,
            );
        }
        self.state.update_companion(&json!({
            "youtubeAuth": {
                "accessToken": "",
                "refreshToken": "",
                "expiresAtMs": 0,
                "scopes": []
            }
        }));
        self.state.update_runtime_status(|st| {
            st.youtube_authenticated = false;
        });
        self.reconnect();
    }

    // ==================== DATA API V3 CONTROL ====================
    fn yt_api_call(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
        use_oauth: bool,
    ) -> Result<Value, String> {
        let body_str = body.map(|b| b.to_string());
        for attempt in 0..2 {
            let hdrs_owned: Vec<(String, String)> = if use_oauth {
                let tok = {
                    let _g = self
                        .refresh_lock
                        .lock()
                        .map_err(|_| "Lock refresh YouTube error".to_string())?;
                    self.ensure_valid_access_token_locked(attempt == 1)?
                };
                let mut h = vec![
                    ("Authorization".to_string(), format!("Bearer {tok}")),
                    ("Accept".to_string(), "application/json".to_string()),
                ];
                if body_str.is_some() {
                    h.push(("Content-Type".to_string(), "application/json".to_string()));
                }
                h
            } else {
                let mut h = vec![("Accept".to_string(), "application/json".to_string())];
                if body_str.is_some() {
                    h.push(("Content-Type".to_string(), "application/json".to_string()));
                }
                h
            };
            let hdr_refs: Vec<(&str, &str)> = hdrs_owned
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();

            let resp = http_request(
                method,
                url,
                &hdr_refs,
                body_str.as_ref().map(|s| s.as_bytes()),
                12_000,
            )?;
            if use_oauth && resp.status == 401 && attempt == 0 {
                let has_refresh = self
                    .state
                    .companion_snapshot()
                    .pointer("/youtubeAuth/refreshToken")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if has_refresh {
                    continue;
                }
            }
            let parsed: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
            if resp.status < 200 || resp.status >= 300 {
                let reason = parsed
                    .pointer("/error/errors/0/reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let msg = parsed
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Error de YouTube Data API");
                if reason.is_empty() {
                    return Err(format!("{msg} (HTTP {})", resp.status));
                }
                return Err(format!("{msg} [{reason}] (HTTP {})", resp.status));
            }
            return Ok(parsed);
        }
        Err("No se pudo completar la petición a YouTube Data API.".to_string())
    }

    pub fn get_channel_info(&self) -> Result<Value, String> {
        let comp = self.state.companion_snapshot();
        let has_token = comp
            .pointer("/youtubeAuth/accessToken")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let api_key = comp
            .pointer("/youtubeAuth/apiKey")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let configured_vid = comp
            .pointer("/youtubeConfig/videoId")
            .and_then(|v| v.as_str())
            .and_then(parse_youtube_video_id)
            .or_else(|| {
                self.active_video_id
                    .lock()
                    .ok()
                    .map(|s| s.clone())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();

        if has_token {
            for b_status in ["active", "upcoming"] {
                let url = format!(
                    "{YT_API_BASE}/liveBroadcasts?part=snippet,status,contentDetails&broadcastStatus={b_status}&broadcastType=all&maxResults=1"
                );
                if let Ok(val) = self.yt_api_call("GET", &url, None, true) {
                    if let Some(item) = val
                        .get("items")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                    {
                        let vid = item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let live_chat_id = item
                            .pointer("/snippet/liveChatId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let title = item
                            .pointer("/snippet/title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let description = item
                            .pointer("/snippet/description")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let privacy = item
                            .pointer("/status/privacyStatus")
                            .and_then(|v| v.as_str())
                            .unwrap_or("public")
                            .to_string();
                        let is_live = b_status == "active";

                        let mut category_id = "20".to_string();
                        let mut tags = json!([]);
                        let mut viewers = 0u64;
                        if !vid.is_empty() {
                            if let Ok(vval) = self.yt_api_call(
                                "GET",
                                &format!("{YT_API_BASE}/videos?part=snippet,liveStreamingDetails&id={}", percent_encode(&vid)),
                                None,
                                true,
                            ) {
                                if let Some(vitem) = vval.get("items").and_then(|v| v.as_array()).and_then(|a| a.first()) {
                                    category_id = vitem.pointer("/snippet/categoryId").and_then(|v| v.as_str()).unwrap_or("20").to_string();
                                    tags = vitem.pointer("/snippet/tags").cloned().unwrap_or_else(|| json!([]));
                                    viewers = vitem
                                        .pointer("/liveStreamingDetails/concurrentViewers")
                                        .and_then(|v| v.as_str())
                                        .and_then(|s| s.parse::<u64>().ok())
                                        .unwrap_or(0);
                                }
                            }
                        }

                        if !live_chat_id.is_empty() {
                            if let Ok(mut g) = self.active_live_chat_id.lock() {
                                *g = live_chat_id.clone();
                            }
                        }
                        if !vid.is_empty() {
                            if let Ok(mut g) = self.active_video_id.lock() {
                                *g = vid.clone();
                            }
                        }

                        return Ok(json!({
                            "ok": true,
                            "authenticated": true,
                            "videoId": vid,
                            "broadcastId": vid,
                            "liveChatId": live_chat_id,
                            "title": title,
                            "description": description,
                            "categoryId": category_id,
                            "privacyStatus": privacy,
                            "tags": tags,
                            "isLive": is_live,
                            "viewers": viewers,
                            "categories": youtube_categories()
                        }));
                    }
                }
            }
        }

        if !configured_vid.is_empty() && (!api_key.is_empty() || has_token) {
            let url = if has_token {
                format!(
                    "{YT_API_BASE}/videos?part=snippet,status,liveStreamingDetails&id={}",
                    percent_encode(&configured_vid)
                )
            } else {
                format!(
                    "{YT_API_BASE}/videos?part=snippet,status,liveStreamingDetails&id={}&key={}",
                    percent_encode(&configured_vid),
                    percent_encode(&api_key)
                )
            };
            let vval = self.yt_api_call("GET", &url, None, has_token)?;
            if let Some(vitem) = vval.get("items").and_then(|v| v.as_array()).and_then(|a| a.first()) {
                let viewers = vitem
                    .pointer("/liveStreamingDetails/concurrentViewers")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let live_chat_id = vitem
                    .pointer("/liveStreamingDetails/activeLiveChatId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let is_live = vitem.pointer("/snippet/liveBroadcastContent").and_then(|v| v.as_str()) == Some("live");
                return Ok(json!({
                    "ok": true,
                    "authenticated": has_token,
                    "videoId": configured_vid,
                    "broadcastId": configured_vid,
                    "liveChatId": live_chat_id,
                    "title": vitem.pointer("/snippet/title").and_then(|v| v.as_str()).unwrap_or(""),
                    "description": vitem.pointer("/snippet/description").and_then(|v| v.as_str()).unwrap_or(""),
                    "categoryId": vitem.pointer("/snippet/categoryId").and_then(|v| v.as_str()).unwrap_or("20"),
                    "privacyStatus": vitem.pointer("/status/privacyStatus").and_then(|v| v.as_str()).unwrap_or("public"),
                    "tags": vitem.pointer("/snippet/tags").cloned().unwrap_or_else(|| json!([])),
                    "isLive": is_live,
                    "viewers": viewers,
                    "categories": youtube_categories()
                }));
            }
        }

        Err("No se encontró una transmisión activa o próxima en YouTube (conecta OAuth o ingresa un Video ID).".to_string())
    }

    pub fn update_channel_info(&self, body: &Value) -> Result<Value, String> {
        let mut target_id = body
            .get("broadcastId")
            .or_else(|| body.get("videoId"))
            .and_then(|v| v.as_str())
            .and_then(parse_youtube_video_id)
            .or_else(|| {
                self.active_video_id
                    .lock()
                    .ok()
                    .map(|s| s.clone())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();

        if target_id.is_empty() {
            if let Ok(info) = self.get_channel_info() {
                target_id = info
                    .get("broadcastId")
                    .or_else(|| info.get("videoId"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
            }
        }
        if target_id.is_empty() {
            return Err("No hay una transmisión activa o próxima en YouTube para editar.".to_string());
        }

        let new_title = body
            .get("title")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().chars().take(100).collect::<String>())
            .filter(|s| !s.is_empty());
        let new_desc = body.get("description").and_then(|v| v.as_str()).map(|s| s.to_string());
        let new_privacy = body
            .get("privacyStatus")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| matches!(s.as_str(), "public" | "unlisted" | "private"));
        let new_cat_id = body
            .get("categoryId")
            .or_else(|| body.get("category_id"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let new_tags: Option<Vec<Value>> = body.get("tags").and_then(|v| v.as_array()).map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .take(15)
                .map(|s| Value::String(s.chars().take(30).collect()))
                .collect()
        });

        let mut updated_broadcast = false;
        if new_title.is_some() || new_desc.is_some() || new_privacy.is_some() {
            // Preserve required snippet.scheduledStartTime from existing liveBroadcast resource
            if let Ok(existing) = self.yt_api_call(
                "GET",
                &format!("{YT_API_BASE}/liveBroadcasts?part=snippet,status&id={}", percent_encode(&target_id)),
                None,
                true,
            ) {
                if let Some(item) = existing.get("items").and_then(|v| v.as_array()).and_then(|a| a.first()) {
                    let mut snippet = item.get("snippet").cloned().unwrap_or_else(|| json!({}));
                    if let Some(obj) = snippet.as_object_mut() {
                        if let Some(ref t) = new_title {
                            obj.insert("title".to_string(), Value::String(t.clone()));
                        }
                        if let Some(ref d) = new_desc {
                            obj.insert("description".to_string(), Value::String(d.clone()));
                        }
                    }
                    let mut status = item.get("status").cloned().unwrap_or_else(|| json!({}));
                    if let Some(obj) = status.as_object_mut() {
                        if let Some(ref p) = new_privacy {
                            obj.insert("privacyStatus".to_string(), Value::String(p.clone()));
                        }
                    }
                    let payload = json!({
                        "id": target_id,
                        "snippet": snippet,
                        "status": status
                    });
                    let _ = self.yt_api_call(
                        "PUT",
                        &format!("{YT_API_BASE}/liveBroadcasts?part=snippet,status"),
                        Some(&payload),
                        true,
                    )?;
                    updated_broadcast = true;
                }
            }
        }

        // Update categoryId/tags (or fallback to videos.update if not a liveBroadcast)
        if new_cat_id.is_some() || new_tags.is_some() || (!updated_broadcast && (new_title.is_some() || new_desc.is_some())) {
            let existing = self.yt_api_call(
                "GET",
                &format!("{YT_API_BASE}/videos?part=snippet&id={}", percent_encode(&target_id)),
                None,
                true,
            )?;
            if let Some(item) = existing.get("items").and_then(|v| v.as_array()).and_then(|a| a.first()) {
                let mut snippet = item.get("snippet").cloned().unwrap_or_else(|| json!({}));
                if let Some(obj) = snippet.as_object_mut() {
                    // Always preserve required snippet.categoryId and snippet.title
                    if let Some(ref cid) = new_cat_id {
                        obj.insert("categoryId".to_string(), Value::String(cid.clone()));
                    } else if !obj.contains_key("categoryId") {
                        obj.insert("categoryId".to_string(), Value::String("20".to_string()));
                    }
                    if let Some(ref t) = new_title {
                        obj.insert("title".to_string(), Value::String(t.clone()));
                    }
                    if let Some(ref d) = new_desc {
                        obj.insert("description".to_string(), Value::String(d.clone()));
                    }
                    if let Some(tags) = new_tags {
                        obj.insert("tags".to_string(), Value::Array(tags));
                    }
                }
                let payload = json!({
                    "id": target_id,
                    "snippet": snippet
                });
                let _ = self.yt_api_call(
                    "PUT",
                    &format!("{YT_API_BASE}/videos?part=snippet"),
                    Some(&payload),
                    true,
                )?;
            }
        }

        self.get_channel_info().or_else(|_| Ok(json!({ "ok": true })))
    }

    pub fn send_chat_message(&self, text: &str) -> Result<(), String> {
        let mut live_chat_id = self
            .active_live_chat_id
            .lock()
            .ok()
            .map(|s| s.clone())
            .unwrap_or_default();
        if live_chat_id.is_empty() {
            live_chat_id = self
                .state
                .companion_snapshot()
                .pointer("/youtubeConfig/liveChatId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
        }
        if live_chat_id.is_empty() {
            if let Ok(info) = self.get_channel_info() {
                live_chat_id = info
                    .get("liveChatId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
            }
        }
        if live_chat_id.is_empty() {
            return Err("No hay un liveChatId activo en YouTube para enviar mensajes.".to_string());
        }

        // YouTube Live Chat hard limit: 200 characters
        let clean: String = text
            .replace(['\r', '\n'], " ")
            .trim()
            .chars()
            .take(200)
            .collect();
        if clean.is_empty() {
            return Err("El mensaje para YouTube está vacío.".to_string());
        }

        let payload = json!({
            "snippet": {
                "liveChatId": live_chat_id,
                "type": "textMessageEvent",
                "textMessageDetails": {
                    "messageText": clean
                }
            }
        });
        let _ = self.yt_api_call(
            "POST",
            &format!("{YT_API_BASE}/liveChat/messages?part=snippet"),
            Some(&payload),
            true,
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn delete_chat_message(&self, message_id: &str) -> Result<(), String> {
        let clean = message_id.trim();
        if clean.is_empty() {
            return Err("message_id vacío".to_string());
        }
        let _ = self.yt_api_call(
            "DELETE",
            &format!("{YT_API_BASE}/liveChat/messages?id={}", percent_encode(clean)),
            None,
            true,
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn ban_or_timeout_user(
        &self,
        author_channel_id: &str,
        duration_sec: Option<u64>,
    ) -> Result<Value, String> {
        let live_chat_id = self
            .active_live_chat_id
            .lock()
            .ok()
            .map(|s| s.clone())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "No hay liveChatId activo en YouTube.".to_string())?;
        let ban_type = if duration_sec.unwrap_or(0) > 0 {
            "temporary"
        } else {
            "permanent"
        };
        let mut snippet = json!({
            "liveChatId": live_chat_id,
            "type": ban_type,
            "bannedUserDetails": { "channelId": author_channel_id.trim() }
        });
        if let Some(d) = duration_sec.filter(|&d| d > 0) {
            if let Some(obj) = snippet.as_object_mut() {
                obj.insert("banDurationSeconds".to_string(), Value::from(d));
            }
        }
        self.yt_api_call(
            "POST",
            &format!("{YT_API_BASE}/liveChat/bans?part=snippet"),
            Some(&json!({ "snippet": snippet })),
            true,
        )
    }

    // ==================== DUAL-MODE BACKGROUND POLLER ====================
    fn sleep_interruptible(&self, total_ms: u64) {
        let mut waited = 0u64;
        while waited < total_ms
            && !self.state.is_shutdown()
            && !self.reconnect_now.load(Ordering::Acquire)
        {
            std::thread::sleep(Duration::from_millis(250));
            waited += 250;
        }
    }

    fn run_loop(&self) {
        while !self.state.is_shutdown() {
            self.reconnect_now.store(false, Ordering::Release);
            self.sync_auth_flag();

            if !self.is_enabled() {
                self.state.update_runtime_status(|st| {
                    st.youtube_connected = false;
                    st.youtube_live = false;
                    st.youtube_viewers = 0;
                    st.youtube_mode.clear();
                    st.youtube_error.clear();
                });
                self.sleep_interruptible(2_000);
                continue;
            }

            let comp = self.state.companion_snapshot();
            let cfg = comp.get("youtubeConfig");
            let auth = comp.get("youtubeAuth");
            let mode = cfg
                .and_then(|c| c.get("mode"))
                .and_then(|v| v.as_str())
                .unwrap_or("auto")
                .trim()
                .to_ascii_lowercase();
            let has_token = auth
                .and_then(|a| a.get("accessToken"))
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let has_api_key = auth
                .and_then(|a| a.get("apiKey"))
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);

            let use_api = mode == "api" || (mode == "auto" && (has_token || has_api_key));

            if use_api {
                match self.run_api_mode_session(has_token) {
                    Ok(()) => {}
                    Err(err) => {
                        let fallback_public = mode == "auto"
                            && (err.contains("quotaExceeded")
                                || err.contains("No se encontró una transmisión activa")
                                || !has_token);
                        if fallback_public {
                            if let Err(pe) = self.run_public_mode_session() {
                                self.state.update_runtime_status(|st| {
                                    st.youtube_connected = false;
                                    st.youtube_error = format!("API: {err} | Público: {pe}");
                                });
                            }
                        } else {
                            self.state.update_runtime_status(|st| {
                                st.youtube_connected = false;
                                st.youtube_error = err;
                            });
                        }
                    }
                }
            } else if let Err(err) = self.run_public_mode_session() {
                self.state.update_runtime_status(|st| {
                    st.youtube_connected = false;
                    st.youtube_error = err;
                });
            }

            if !self.state.is_shutdown() && !self.reconnect_now.load(Ordering::Acquire) {
                self.sleep_interruptible(25_000);
            }
        }
    }

    fn run_api_mode_session(&self, has_token: bool) -> Result<(), String> {
        let info = self.get_channel_info()?;
        let live_chat_id = info
            .get("liveChatId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if live_chat_id.is_empty() {
            return Err("No se encontró una transmisión activa con chat en YouTube Data API.".to_string());
        }
        let video_id = info
            .get("videoId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let title = info
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let viewers = info.get("viewers").and_then(|v| v.as_u64()).unwrap_or(0);
        let is_live = info.get("isLive").and_then(|v| v.as_bool()).unwrap_or(true);

        if let Ok(mut g) = self.active_live_chat_id.lock() {
            *g = live_chat_id.clone();
        }
        if let Ok(mut g) = self.active_video_id.lock() {
            *g = video_id.clone();
        }

        self.state.update_runtime_status(|st| {
            st.youtube_connected = true;
            st.youtube_live = is_live;
            st.youtube_viewers = viewers;
            st.youtube_mode = "api".to_string();
            st.youtube_video_id = video_id.clone();
            st.youtube_broadcast_title = title.clone();
            st.youtube_error.clear();
        });

        let api_key = self
            .state
            .companion_snapshot()
            .pointer("/youtubeAuth/apiKey")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let mut page_token = String::new();
        let mut seen_ids = HashSet::<String>::new();
        let mut first_batch = true;
        let mut seen_sub_ids = HashSet::<String>::new();
        let mut first_sub_batch = true;
        let mut last_sub_poll = Instant::now() - Duration::from_secs(60);

        while !self.state.is_shutdown() && !self.reconnect_now.load(Ordering::Acquire) {
            let mut url = format!(
                "{YT_API_BASE}/liveChat/messages?liveChatId={}&part=id,snippet,authorDetails",
                percent_encode(&live_chat_id)
            );
            if !page_token.is_empty() {
                url.push_str(&format!("&pageToken={}", percent_encode(&page_token)));
            }
            if !has_token && !api_key.is_empty() {
                url.push_str(&format!("&key={}", percent_encode(&api_key)));
            }

            let resp = self.yt_api_call("GET", &url, None, has_token)?;
            let next_token = resp
                .get("nextPageToken")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !next_token.is_empty() {
                page_token = next_token;
            }
            let wait_ms = resp
                .get("pollingIntervalMillis")
                .and_then(|v| v.as_u64())
                .unwrap_or(5_000)
                .clamp(2_500, 15_000);

            if let Some(items) = resp.get("items").and_then(|v| v.as_array()) {
                for item in items {
                    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if !id.is_empty() {
                        if seen_ids.contains(id) {
                            continue;
                        }
                        if seen_ids.len() > 2_000 {
                            seen_ids.clear();
                        }
                        seen_ids.insert(id.to_string());
                    }
                    // Seed seen_ids on the first batch so historical messages/alerts don't replay on connect
                    if first_batch {
                        continue;
                    }
                    self.handle_data_api_item(item);
                }
            }
            first_batch = false;

            if has_token && last_sub_poll.elapsed() >= Duration::from_secs(60) {
                last_sub_poll = Instant::now();
                let sub_url = format!(
                    "{YT_API_BASE}/subscriptions?part=subscriberSnippet&myRecentSubscribers=true&maxResults=5"
                );
                if let Ok(sub_resp) = self.yt_api_call("GET", &sub_url, None, true) {
                    if let Some(items) = sub_resp.get("items").and_then(|v| v.as_array()) {
                        for item in items {
                            let sid = item
                                .pointer("/subscriberSnippet/channelId")
                                .or_else(|| item.get("id"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if sid.is_empty() || seen_sub_ids.contains(sid) {
                                continue;
                            }
                            if seen_sub_ids.len() > 500 {
                                seen_sub_ids.clear();
                            }
                            seen_sub_ids.insert(sid.to_string());
                            if first_sub_batch {
                                continue;
                            }
                            let name = item
                                .pointer("/subscriberSnippet/title")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Nuevo Suscriptor");
                            self.state.dispatch_alert(
                                json!({
                                    "type": "follow",
                                    "platform": "youtube",
                                    "user": name,
                                    "message": ""
                                }),
                                true,
                            );
                        }
                    }
                    first_sub_batch = false;
                }
            }

            self.sleep_interruptible(wait_ms);
        }

        self.state.update_runtime_status(|st| {
            st.youtube_connected = false;
        });
        Ok(())
    }

    pub(crate) fn handle_data_api_item(&self, item: &Value) {
        let Some(snippet) = item.get("snippet") else {
            return;
        };
        let ev_type = snippet.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let author = item.get("authorDetails");
        let display_name = author
            .and_then(|a| a.get("displayName"))
            .and_then(|v| v.as_str())
            .unwrap_or("YouTubeViewer");
        let username = author
            .and_then(|a| a.get("channelId"))
            .and_then(|v| v.as_str())
            .unwrap_or(display_name)
            .to_ascii_lowercase();
        let badges = parse_api_author_badges(author);
        let id = item
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| format!("yt-{s}"))
            .unwrap_or_else(|| format!("yt-{}", now_unix_ms()));

        match ev_type {
            "textMessageEvent" => {
                let text = snippet
                    .pointer("/textMessageDetails/messageText")
                    .or_else(|| snippet.get("displayMessage"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    return;
                }
                let tokens = self.emotes.tokenize(text, "", &self.state);
                self.chat_router.handle_incoming(IncomingChatMsg {
                    id,
                    platform: "youtube".to_string(),
                    username: username.clone(),
                    display_name: display_name.to_string(),
                    color: pick_yt_color(&username),
                    badges,
                    raw_text: text.to_string(),
                    tokens,
                    is_action: false,
                    is_first_message: false,
                    is_highlight: false,
                });
            }
            "superChatEvent" => {
                let sc = snippet.get("superChatDetails");
                let amount_display = sc
                    .and_then(|s| s.get("amountDisplayString"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Super Chat");
                let micros = sc
                    .and_then(|s| s.get("amountMicros"))
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(1_000_000);
                let comment = sc
                    .and_then(|s| s.get("userComment"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                self.state.dispatch_alert(
                    json!({
                        "type": "cheer",
                        "platform": "youtube",
                        "user": display_name,
                        "bits": (micros / 10_000).max(1),
                        "amountDisplay": amount_display,
                        "message": comment
                    }),
                    true,
                );
                if !comment.is_empty() {
                    let tokens = self.emotes.tokenize(comment, "", &self.state);
                    self.chat_router.handle_incoming(IncomingChatMsg {
                        id,
                        platform: "youtube".to_string(),
                        username: username.clone(),
                        display_name: display_name.to_string(),
                        color: "#ffb800".to_string(),
                        badges,
                        raw_text: format!("[{amount_display}] {comment}"),
                        tokens,
                        is_action: false,
                        is_first_message: false,
                        is_highlight: true,
                    });
                }
            }
            "superStickerEvent" => {
                let ss = snippet.get("superStickerDetails");
                let amount_display = ss
                    .and_then(|s| s.get("amountDisplayString"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Super Sticker");
                let alt = ss
                    .and_then(|s| s.pointer("/superStickerMetadata/altText"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Super Sticker");
                self.state.dispatch_alert(
                    json!({
                        "type": "cheer",
                        "platform": "youtube",
                        "user": display_name,
                        "bits": 100,
                        "amountDisplay": amount_display,
                        "message": alt
                    }),
                    true,
                );
            }
            "newSponsorEvent" => {
                let tier = snippet
                    .pointer("/newSponsorDetails/memberLevelName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Miembro");
                self.state.dispatch_alert(
                    json!({
                        "type": "sub",
                        "platform": "youtube",
                        "user": display_name,
                        "tier": tier,
                        "months": 1,
                        "message": ""
                    }),
                    true,
                );
            }
            "memberMilestoneChatEvent" => {
                let det = snippet.get("memberMilestoneChatDetails");
                let tier = det
                    .and_then(|d| d.get("memberLevelName"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Miembro");
                let months = det
                    .and_then(|d| d.get("memberMonth"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                let msg = det
                    .and_then(|d| d.get("userComment"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                self.state.dispatch_alert(
                    json!({
                        "type": "resub",
                        "platform": "youtube",
                        "user": display_name,
                        "tier": tier,
                        "months": months,
                        "message": msg
                    }),
                    true,
                );
            }
            "membershipGiftingEvent" => {
                let count = snippet
                    .pointer("/membershipGiftingDetails/giftMembershipsCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .max(1);
                self.state.dispatch_alert(
                    json!({
                        "type": "giftsub",
                        "platform": "youtube",
                        "user": display_name,
                        "count": count,
                        "message": ""
                    }),
                    true,
                );
            }
            "messageDeletedEvent" | "tombstone" => {
                let deleted_id = snippet
                    .pointer("/messageDeletedDetails/deletedMessageId")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("id").and_then(|v| v.as_str()))
                    .unwrap_or("");
                if !deleted_id.is_empty() {
                    self.state
                        .ws_hub
                        .broadcast("chat:delete", json!({ "id": format!("yt-{deleted_id}") }));
                }
            }
            "userBannedEvent" => {
                if let Some(cid) = snippet
                    .pointer("/userBannedDetails/bannedUserDetails/channelId")
                    .and_then(|v| v.as_str())
                {
                    let low = cid.trim().to_ascii_lowercase();
                    self.state.clear_recent_chat_scoped(Some("youtube"), Some(&low));
                    self.state.ws_hub.broadcast(
                        "chat:clear",
                        json!({ "platform": "youtube", "username": low }),
                    );
                }
            }
            _ => {}
        }
    }

    // ==================== PUBLIC ZERO-QUOTA INNERTUBE MODE ====================
    fn run_public_mode_session(&self) -> Result<(), String> {
        let comp = self.state.companion_snapshot();
        let cfg = comp.get("youtubeConfig");
        let explicit_vid = cfg
            .and_then(|c| c.get("videoId"))
            .and_then(|v| v.as_str())
            .and_then(parse_youtube_video_id);
        let handle_or_channel = cfg
            .and_then(|c| c.get("channelHandle"))
            .and_then(|v| v.as_str())
            .and_then(parse_youtube_handle_or_channel)
            .or_else(|| {
                cfg.and_then(|c| c.get("channelId"))
                    .and_then(|v| v.as_str())
                    .and_then(parse_youtube_handle_or_channel)
            });

        let video_id = match explicit_vid {
            Some(v) => v,
            None => {
                let target = handle_or_channel.ok_or_else(|| {
                    "Ingresá un @handle, Channel ID o URL de directo de YouTube en Configuración."
                        .to_string()
                })?;
                match resolve_live_video_id_public(&target)? {
                    Some(v) => v,
                    None => {
                        self.state.update_runtime_status(|st| {
                            st.youtube_connected = false;
                            st.youtube_live = false;
                            st.youtube_mode = "public".to_string();
                            st.youtube_error = "Canal offline en YouTube (reintentando en 30s).".to_string();
                        });
                        return Ok(());
                    }
                }
            }
        };

        let popout_url = format!("https://www.youtube.com/live_chat?is_popout=1&v={video_id}");
        let mut bootstrap = fetch_innertube_bootstrap(&popout_url)?;
        if let Ok(mut g) = self.active_video_id.lock() {
            *g = video_id.clone();
        }
        self.state.update_runtime_status(|st| {
            st.youtube_connected = true;
            st.youtube_live = true;
            st.youtube_mode = "public".to_string();
            st.youtube_video_id = video_id.clone();
            st.youtube_error.clear();
        });

        let mut seen_ids = HashSet::<String>::new();
        let mut first_batch = true;
        let mut failures = 0u32;

        while !self.state.is_shutdown() && !self.reconnect_now.load(Ordering::Acquire) {
            let poll_url = format!(
                "https://www.youtube.com/youtubei/v1/live_chat/get_live_chat?key={}&prettyPrint=false",
                percent_encode(&bootstrap.api_key)
            );
            let payload = json!({
                "context": {
                    "client": {
                        "clientName": "WEB",
                        "clientVersion": bootstrap.client_version
                    }
                },
                "continuation": bootstrap.continuation
            })
            .to_string();

            let resp = http_request(
                "POST",
                &poll_url,
                &[
                    ("Content-Type", "application/json"),
                    ("Accept", "application/json"),
                    ("User-Agent", YT_BROWSER_UA),
                    ("Origin", "https://www.youtube.com"),
                    ("Referer", &popout_url),
                ],
                Some(payload.as_bytes()),
                12_000,
            );

            let body = match resp {
                Ok(r) if r.status >= 200 && r.status < 300 => {
                    failures = 0;
                    r.body
                }
                _ => {
                    failures += 1;
                    if failures >= 3 {
                        match fetch_innertube_bootstrap(&popout_url) {
                            Ok(next_b) => {
                                bootstrap = next_b;
                                failures = 0;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    self.sleep_interruptible(3_000);
                    continue;
                }
            };

            let val: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(_) => {
                    failures += 1;
                    self.sleep_interruptible(3_000);
                    continue;
                }
            };

            let Some(cont_root) = val.pointer("/continuationContents/liveChatContinuation") else {
                break;
            };

            if let Some(actions) = cont_root.get("actions").and_then(|v| v.as_array()) {
                for action in actions {
                    self.handle_innertube_action(action, &mut seen_ids, first_batch);
                }
            }
            first_batch = false;

            let (next_cont, timeout_ms) = extract_next_continuation(cont_root);
            if let Some(nc) = next_cont {
                bootstrap.continuation = nc;
            } else {
                break;
            }

            self.sleep_interruptible(timeout_ms.clamp(1_500, 15_000));
        }

        self.state.update_runtime_status(|st| {
            st.youtube_connected = false;
        });
        Ok(())
    }

    pub(crate) fn handle_innertube_action(
        &self,
        action: &Value,
        seen_ids: &mut HashSet<String>,
        seed_only: bool,
    ) {
        if let Some(item) = action.pointer("/addChatItemAction/item") {
            if let Some(r) = item.get("liveChatTextMessageRenderer") {
                let raw_id = r.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if !record_seen(seen_ids, raw_id) || seed_only {
                    return;
                }
                let display_name = extract_simple_or_runs_text(r.get("authorName"))
                    .unwrap_or_else(|| "YouTubeViewer".to_string());
                let author_id = r
                    .get("authorExternalChannelId")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&display_name)
                    .to_ascii_lowercase();
                let runs = r
                    .pointer("/message/runs")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let raw_text = extract_runs_plain_text(&runs);
                let tokens = self
                    .emotes
                    .tokenize_youtube_runs(&runs, &raw_text, &self.state);
                let badges = parse_innertube_badges(r.get("authorBadges"));

                self.chat_router.handle_incoming(IncomingChatMsg {
                    id: format!("yt-{raw_id}"),
                    platform: "youtube".to_string(),
                    username: author_id.clone(),
                    display_name,
                    color: pick_yt_color(&author_id),
                    badges,
                    raw_text,
                    tokens,
                    is_action: false,
                    is_first_message: false,
                    is_highlight: false,
                });
            } else if let Some(r) = item.get("liveChatPaidMessageRenderer") {
                let raw_id = r.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if !record_seen(seen_ids, raw_id) || seed_only {
                    return;
                }
                let display_name = extract_simple_or_runs_text(r.get("authorName"))
                    .unwrap_or_else(|| "YouTubeViewer".to_string());
                let amount_display = extract_simple_or_runs_text(r.get("purchaseAmountText"))
                    .unwrap_or_else(|| "Super Chat".to_string());
                let runs = r
                    .pointer("/message/runs")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let msg = extract_runs_plain_text(&runs);
                self.state.dispatch_alert(
                    json!({
                        "type": "cheer",
                        "platform": "youtube",
                        "user": display_name,
                        "bits": 100,
                        "amountDisplay": amount_display,
                        "message": msg
                    }),
                    true,
                );
                if !msg.trim().is_empty() {
                    let tokens = self
                        .emotes
                        .tokenize_youtube_runs(&runs, &msg, &self.state);
                    let author_id = r
                        .get("authorExternalChannelId")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&display_name)
                        .to_ascii_lowercase();
                    self.chat_router.handle_incoming(IncomingChatMsg {
                        id: format!("yt-{raw_id}"),
                        platform: "youtube".to_string(),
                        username: author_id,
                        display_name,
                        color: "#ffb800".to_string(),
                        badges: parse_innertube_badges(r.get("authorBadges")),
                        raw_text: format!("[{amount_display}] {msg}"),
                        tokens,
                        is_action: false,
                        is_first_message: false,
                        is_highlight: true,
                    });
                }
            } else if let Some(r) = item.get("liveChatPaidStickerRenderer") {
                let raw_id = r.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if !record_seen(seen_ids, raw_id) || seed_only {
                    return;
                }
                let display_name = extract_simple_or_runs_text(r.get("authorName"))
                    .unwrap_or_else(|| "YouTubeViewer".to_string());
                let amount_display = extract_simple_or_runs_text(r.get("purchaseAmountText"))
                    .unwrap_or_else(|| "Super Sticker".to_string());
                let alt = r
                    .pointer("/sticker/accessibility/accessibilityData/label")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Super Sticker");
                self.state.dispatch_alert(
                    json!({
                        "type": "cheer",
                        "platform": "youtube",
                        "user": display_name,
                        "bits": 100,
                        "amountDisplay": amount_display,
                        "message": alt
                    }),
                    true,
                );
            } else if let Some(r) = item.get("liveChatMembershipItemRenderer") {
                let raw_id = r.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if !record_seen(seen_ids, raw_id) || seed_only {
                    return;
                }
                let display_name = extract_simple_or_runs_text(r.get("authorName"))
                    .unwrap_or_else(|| "Miembro".to_string());
                let primary =
                    extract_simple_or_runs_text(r.get("headerPrimaryText")).unwrap_or_default();
                let subtext =
                    extract_simple_or_runs_text(r.get("headerSubtext")).unwrap_or_default();
                let msg = r
                    .pointer("/message/runs")
                    .and_then(|v| v.as_array())
                    .map(|runs| extract_runs_plain_text(runs))
                    .unwrap_or_default();
                let months = extract_first_number(&primary)
                    .or_else(|| extract_first_number(&subtext))
                    .unwrap_or(1);
                let ev_type = if months >= 2 || primary.to_ascii_lowercase().contains("month") || primary.to_ascii_lowercase().contains("mes") {
                    "resub"
                } else {
                    "sub"
                };
                let tier = if !subtext.is_empty() { subtext } else { "Miembro YouTube".to_string() };
                self.state.dispatch_alert(
                    json!({
                        "type": ev_type,
                        "platform": "youtube",
                        "user": display_name,
                        "tier": tier,
                        "months": months,
                        "message": msg
                    }),
                    true,
                );
            } else if let Some(r) = item.get("liveChatSponsorshipsGiftPurchaseAnnouncementRenderer") {
                let raw_id = r.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if !record_seen(seen_ids, raw_id) || seed_only {
                    return;
                }
                let hdr = r.pointer("/header/liveChatSponsorshipsHeaderRenderer");
                let gifter = hdr
                    .and_then(|h| extract_simple_or_runs_text(h.get("authorName")))
                    .unwrap_or_else(|| "Miembro".to_string());
                let primary = hdr
                    .and_then(|h| extract_simple_or_runs_text(h.get("primaryText")))
                    .unwrap_or_default();
                let count = extract_first_number(&primary).unwrap_or(1).max(1);
                self.state.dispatch_alert(
                    json!({
                        "type": "giftsub",
                        "platform": "youtube",
                        "user": gifter,
                        "count": count,
                        "message": ""
                    }),
                    true,
                );
            }
            return;
        }

        if seed_only {
            return;
        }

        if let Some(target_id) = action
            .pointer("/markChatItemAsDeletedAction/targetItemId")
            .or_else(|| action.pointer("/removeChatItemAction/targetItemId"))
            .and_then(|v| v.as_str())
        {
            self.state
                .ws_hub
                .broadcast("chat:delete", json!({ "id": format!("yt-{target_id}") }));
        } else if let Some(author_id) = action
            .pointer("/markChatItemsByAuthorAsDeletedAction/externalChannelId")
            .and_then(|v| v.as_str())
        {
            let low = author_id.trim().to_ascii_lowercase();
            self.state.clear_recent_chat_scoped(Some("youtube"), Some(&low));
            self.state.ws_hub.broadcast(
                "chat:clear",
                json!({ "platform": "youtube", "username": low }),
            );
        }
    }
}

impl PlatformChatSender for YouTubeClient {
    fn send_message(&self, text: &str) -> Result<(), String> {
        self.send_chat_message(text)
    }

    fn is_send_ready(&self) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let comp = self.state.companion_snapshot();
        let has_tok = comp
            .pointer("/youtubeAuth/accessToken")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let has_chat = self
            .active_live_chat_id
            .lock()
            .ok()
            .map(|s| !s.is_empty())
            .unwrap_or(false)
            || comp
                .pointer("/youtubeConfig/liveChatId")
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
        has_tok && has_chat
    }
}

#[derive(Debug, Clone)]
pub(crate) struct InnertubeBootstrap {
    pub api_key: String,
    pub client_version: String,
    pub continuation: String,
}

fn fetch_yt_html(url: &str) -> Result<String, String> {
    let resp = http_request(
        "GET",
        url,
        &[
            ("User-Agent", YT_BROWSER_UA),
            ("Accept-Language", "es-ES,es;q=0.9,en;q=0.8"),
            ("Cookie", "CONSENT=YES+cb.20210328-17-p0.en+FX+667"),
        ],
        None,
        12_000,
    )?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(format!("YouTube devolvió HTTP {}", resp.status));
    }
    Ok(String::from_utf8_lossy(&resp.body).to_string())
}

fn resolve_live_video_id_public(handle_or_channel: &str) -> Result<Option<String>, String> {
    let url = format!("https://www.youtube.com/{handle_or_channel}/live");
    let html = fetch_yt_html(&url)?;
    if let Some(id) = extract_live_video_id_from_html(&html) {
        return Ok(Some(id));
    }
    Ok(None)
}

pub(crate) fn extract_live_video_id_from_html(html: &str) -> Option<String> {
    let has_live_marker = html.contains(r#""isLiveNow":true"#)
        || html.contains(r#""isLive":true"#)
        || html.contains(r#""liveBroadcastContent":"live""#);
    if !has_live_marker {
        return None;
    }
    if let Some(canon) = extract_quoted_after(html, r#"rel="canonical" href="https://www.youtube.com/watch?v="#) {
        let cand: String = canon.chars().take(11).collect();
        if is_valid_video_id(&cand) {
            return Some(cand);
        }
    }
    if let Some(vid) = extract_quoted_after(html, r#""videoId":""#) {
        if is_valid_video_id(&vid) {
            return Some(vid);
        }
    }
    None
}

fn fetch_innertube_bootstrap(popout_url: &str) -> Result<InnertubeBootstrap, String> {
    let html = fetch_yt_html(popout_url)?;
    extract_innertube_bootstrap(&html)
}

pub(crate) fn extract_innertube_bootstrap(html: &str) -> Result<InnertubeBootstrap, String> {
    let api_key = extract_quoted_after(html, r#""INNERTUBE_API_KEY":""#)
        .ok_or_else(|| "No se encontró INNERTUBE_API_KEY en el chat público de YouTube.".to_string())?;
    let client_version = extract_quoted_after(html, r#""INNERTUBE_CONTEXT_CLIENT_VERSION":""#)
        .unwrap_or_else(|| "2.20260101.00.00".to_string());
    let continuation = extract_quoted_after(html, r#""invalidationContinuationData":{"invalidationId":{"objectSource""#)
        .and_then(|_| extract_quoted_after(html, r#""continuation":""#))
        .or_else(|| extract_quoted_after(html, r#""timedContinuationData":{"timeoutMs":"#))
        .and_then(|_| extract_quoted_after(html, r#""continuation":""#))
        .or_else(|| extract_quoted_after(html, r#""continuation":""#))
        .ok_or_else(|| "No se encontró token de continuación de chat en YouTube.".to_string())?;

    Ok(InnertubeBootstrap {
        api_key,
        client_version,
        continuation,
    })
}

fn extract_quoted_after(haystack: &str, marker: &str) -> Option<String> {
    let idx = haystack.find(marker)?;
    let rest = &haystack[idx + marker.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_next_continuation(cont_root: &Value) -> (Option<String>, u64) {
    let Some(arr) = cont_root.get("continuations").and_then(|v| v.as_array()) else {
        return (None, 4_000);
    };
    for c in arr {
        for key in ["invalidationContinuationData", "timedContinuationData", "liveChatReplayContinuationData"] {
            if let Some(d) = c.get(key) {
                let tok = d.get("continuation").and_then(|v| v.as_str()).map(|s| s.to_string());
                let timeout = d.get("timeoutMs").and_then(|v| v.as_u64()).unwrap_or(3_500);
                if tok.is_some() {
                    return (tok, timeout);
                }
            }
        }
    }
    (None, 4_000)
}

fn record_seen(seen_ids: &mut HashSet<String>, id: &str) -> bool {
    if id.is_empty() {
        return true;
    }
    if seen_ids.contains(id) {
        return false;
    }
    if seen_ids.len() > 2_000 {
        seen_ids.clear();
    }
    seen_ids.insert(id.to_string());
    true
}

fn parse_api_author_badges(author: Option<&Value>) -> Value {
    let mut out = Vec::new();
    if let Some(a) = author {
        if a.get("isChatOwner").and_then(|v| v.as_bool()).unwrap_or(false) {
            out.push(json!({ "type": "owner", "label": "CANAL", "icon": "👑" }));
        }
        if a.get("isChatModerator").and_then(|v| v.as_bool()).unwrap_or(false) {
            out.push(json!({ "type": "moderator", "label": "MOD", "icon": "⚔️" }));
        }
        if a.get("isChatSponsor").and_then(|v| v.as_bool()).unwrap_or(false) {
            out.push(json!({ "type": "member", "label": "MIEMBRO", "icon": "⭐" }));
        }
        if a.get("isVerified").and_then(|v| v.as_bool()).unwrap_or(false) {
            out.push(json!({ "type": "verified", "label": "VERIF", "icon": "✔️" }));
        }
    }
    Value::Array(out)
}

fn parse_innertube_badges(raw_badges: Option<&Value>) -> Value {
    let mut out = Vec::new();
    let Some(arr) = raw_badges.and_then(|v| v.as_array()) else {
        return Value::Array(out);
    };
    for b in arr {
        let icon_type = b
            .pointer("/liveChatAuthorBadgeRenderer/icon/iconType")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        let tooltip = b
            .pointer("/liveChatAuthorBadgeRenderer/tooltip")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if icon_type == "OWNER" {
            out.push(json!({ "type": "owner", "label": "CANAL", "icon": "👑" }));
        } else if icon_type == "MODERATOR" {
            out.push(json!({ "type": "moderator", "label": "MOD", "icon": "⚔️" }));
        } else if icon_type == "VERIFIED" {
            out.push(json!({ "type": "verified", "label": "VERIF", "icon": "✔️" }));
        } else if b.pointer("/liveChatAuthorBadgeRenderer/customThumbnail").is_some()
            || tooltip.contains("member")
            || tooltip.contains("miembro")
        {
            out.push(json!({ "type": "member", "label": "MIEMBRO", "icon": "⭐" }));
        }
    }
    Value::Array(out)
}

fn extract_simple_or_runs_text(val: Option<&Value>) -> Option<String> {
    let v = val?;
    if let Some(s) = v.get("simpleText").and_then(|x| x.as_str()) {
        return Some(s.to_string());
    }
    if let Some(runs) = v.get("runs").and_then(|x| x.as_array()) {
        let t = extract_runs_plain_text(runs);
        if !t.is_empty() {
            return Some(t);
        }
    }
    None
}

fn extract_runs_plain_text(runs: &[Value]) -> String {
    let mut out = String::new();
    for run in runs {
        if let Some(t) = run.get("text").and_then(|v| v.as_str()) {
            out.push_str(t);
        } else if let Some(em) = run.get("emoji") {
            if let Some(sc) = em
                .get("shortcuts")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
            {
                out.push_str(sc);
            } else if let Some(eid) = em.get("emojiId").and_then(|v| v.as_str()) {
                out.push_str(eid);
            }
        }
    }
    out
}

fn extract_first_number(text: &str) -> Option<u64> {
    let mut digits = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.parse::<u64>().ok()
}

fn pick_yt_color(name: &str) -> String {
    let sum: usize = name.bytes().map(|b| b as usize).sum();
    YT_COLORS[sum % YT_COLORS.len()].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::community::CommunityEngine;
    use crate::ws_hub::WsHub;
    use std::path::PathBuf;

    fn test_yt_client() -> YouTubeClient {
        let dir = std::env::temp_dir().join(format!("comfy_yt_test_{}", now_unix_ms()));
        let ws = Arc::new(WsHub::new());
        let state = Arc::new(AppState::load(dir, PathBuf::new(), Vec::new(), ws));
        let emotes = Arc::new(EmoteEngine::new());
        let community = Arc::new(CommunityEngine::new(Arc::clone(&state)));
        let router = Arc::new(ChatRouter::new(
            Arc::clone(&state),
            Arc::clone(&emotes),
            community,
        ));
        YouTubeClient::new(state, emotes, router)
    }

    #[test]
    fn test_parse_youtube_video_id_and_handle() {
        assert_eq!(parse_youtube_video_id("dQw4w9WgXcQ"), Some("dQw4w9WgXcQ".to_string()));
        assert_eq!(
            parse_youtube_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=12s"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            parse_youtube_video_id("https://youtu.be/dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            parse_youtube_video_id("https://www.youtube.com/live/dQw4w9WgXcQ?feature=share"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(parse_youtube_video_id("not-valid"), None);

        assert_eq!(
            parse_youtube_handle_or_channel("https://www.youtube.com/@ComfyGamers/live"),
            Some("@ComfyGamers".to_string())
        );
        assert_eq!(
            parse_youtube_handle_or_channel("UC1234567890123456789012"),
            Some("channel/UC1234567890123456789012".to_string())
        );
        assert_eq!(
            parse_youtube_handle_or_channel("@MiCanal"),
            Some("@MiCanal".to_string())
        );
    }

    #[test]
    fn test_extract_innertube_bootstrap() {
        let html = r#"<script>ytcfg.set({"INNERTUBE_API_KEY":"AIzaSyTestKey123","INNERTUBE_CONTEXT_CLIENT_VERSION":"2.20261201.00.00"});</script>
        <script>var ytInitialData = {"continuations":[{"invalidationContinuationData":{"invalidationId":{"objectSource":1},"continuation":"CONT_ABC_123"}}]};</script>"#;
        let b = extract_innertube_bootstrap(html).unwrap();
        assert_eq!(b.api_key, "AIzaSyTestKey123");
        assert_eq!(b.client_version, "2.20261201.00.00");
        assert_eq!(b.continuation, "CONT_ABC_123");
    }

    #[test]
    fn test_parse_innertube_renderers() {
        let yt = test_yt_client();
        let mut seen = HashSet::new();

        // Seed batch must NOT emit chat/alerts
        let old_msg = json!({
            "addChatItemAction": {
                "item": {
                    "liveChatTextMessageRenderer": {
                        "id": "old1",
                        "authorName": { "simpleText": "OldUser" },
                        "authorExternalChannelId": "UCOLD",
                        "message": { "runs": [{ "text": "viejo" }] }
                    }
                }
            }
        });
        yt.handle_innertube_action(&old_msg, &mut seen, true);
        assert!(yt.state.recent_chat_snapshot().is_empty());

        // Live text message with custom emoji
        let live_msg = json!({
            "addChatItemAction": {
                "item": {
                    "liveChatTextMessageRenderer": {
                        "id": "m1",
                        "authorName": { "simpleText": "YTViewer" },
                        "authorExternalChannelId": "UC123",
                        "authorBadges": [{ "liveChatAuthorBadgeRenderer": { "icon": { "iconType": "MODERATOR" }, "tooltip": "Moderator" } }],
                        "message": {
                            "runs": [
                                { "text": "Hola " },
                                {
                                    "emoji": {
                                        "isCustomEmoji": true,
                                        "shortcuts": [":comfy:"],
                                        "image": { "thumbnails": [{ "url": "https://yt.gg/comfy.png" }] }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        });
        yt.handle_innertube_action(&live_msg, &mut seen, false);
        let chat = yt.state.recent_chat_snapshot();
        assert_eq!(chat.len(), 1);
        assert_eq!(chat[0]["platform"], json!("youtube"));
        assert!(chat[0]["tokens"].as_array().unwrap().iter().any(|t| t["provider"] == json!("youtube")));

        // Super Chat
        let sc = json!({
            "addChatItemAction": {
                "item": {
                    "liveChatPaidMessageRenderer": {
                        "id": "sc1",
                        "authorName": { "simpleText": "SuperFan" },
                        "purchaseAmountText": { "simpleText": "$10.00" },
                        "message": { "runs": [{ "text": "Grande!" }] }
                    }
                }
            }
        });
        yt.handle_innertube_action(&sc, &mut seen, false);

        // Membership
        let mem = json!({
            "addChatItemAction": {
                "item": {
                    "liveChatMembershipItemRenderer": {
                        "id": "mem1",
                        "authorName": { "simpleText": "NewMember" },
                        "headerSubtext": { "simpleText": "Nivel Gold" }
                    }
                }
            }
        });
        yt.handle_innertube_action(&mem, &mut seen, false);

        // Gift membership
        let gift = json!({
            "addChatItemAction": {
                "item": {
                    "liveChatSponsorshipsGiftPurchaseAnnouncementRenderer": {
                        "id": "gift1",
                        "header": {
                            "liveChatSponsorshipsHeaderRenderer": {
                                "authorName": { "simpleText": "GifterYT" },
                                "primaryText": { "runs": [{ "text": "Gifted 5 memberships" }] }
                            }
                        }
                    }
                }
            }
        });
        yt.handle_innertube_action(&gift, &mut seen, false);

        let hist = yt.state.companion_snapshot()["eventHistory"].as_array().unwrap().clone();
        assert_eq!(hist.len(), 3);
        assert_eq!(hist[0]["type"], json!("giftsub"));
        assert_eq!(hist[0]["count"], json!(5));
        assert_eq!(hist[1]["type"], json!("sub"));
        assert_eq!(hist[1]["platform"], json!("youtube"));
        assert_eq!(hist[2]["type"], json!("cheer"));
        assert_eq!(hist[2]["amountDisplay"], json!("$10.00"));

        // Delete action executes cleanly
        yt.handle_innertube_action(
            &json!({ "markChatItemAsDeletedAction": { "targetItemId": "m1" } }),
            &mut seen,
            false,
        );
    }

    #[test]
    fn test_parse_data_api_v3_items() {
        let yt = test_yt_client();
        yt.handle_data_api_item(&json!({
            "id": "api1",
            "snippet": {
                "type": "textMessageEvent",
                "textMessageDetails": { "messageText": "Saludos desde API" }
            },
            "authorDetails": {
                "displayName": "ApiUser",
                "channelId": "UCAPI1",
                "isChatOwner": true,
                "isChatSponsor": true
            }
        }));
        let chat = yt.state.recent_chat_snapshot();
        assert_eq!(chat.len(), 1);
        assert_eq!(chat[0]["id"], json!("yt-api1"));
        assert_eq!(chat[0]["platform"], json!("youtube"));
        assert_eq!(chat[0]["badges"][0]["type"], json!("owner"));

        yt.handle_data_api_item(&json!({
            "id": "sc_api",
            "snippet": {
                "type": "superChatEvent",
                "superChatDetails": {
                    "amountDisplayString": "ARS 5.000",
                    "amountMicros": "5000000000",
                    "userComment": "Gracias!"
                }
            },
            "authorDetails": { "displayName": "Donador", "channelId": "UCDON" }
        }));
        let hist = yt.state.companion_snapshot()["eventHistory"].as_array().unwrap().clone();
        assert_eq!(hist[0]["type"], json!("cheer"));
        assert_eq!(hist[0]["amountDisplay"], json!("ARS 5.000"));
        assert_eq!(hist[0]["platform"], json!("youtube"));
    }
}

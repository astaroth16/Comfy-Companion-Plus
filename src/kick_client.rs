use crate::chat_router::{ChatRouter, IncomingChatMsg, PlatformChatSender};
use crate::community::CommunityEngine;
use crate::crypto_util::{
    generate_pkce_pair, generate_uuid_v4, percent_encode, random_token_base64url,
};
use crate::emotes::EmoteEngine;
use crate::state::{now_unix_ms, AppState};
use crate::winhttp_client::{http_request, WinHttpWebSocket};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const KICK_SCOPES: &str = "user:read channel:read channel:write chat:write moderation:ban moderation:chat_message:manage channel:rewards:read kicks:read";
const KICK_OAUTH_BASE: &str = "https://id.kick.com";
const KICK_API_BASE: &str = "https://api.kick.com";
const KICK_DEFAULT_PUSHER_KEY: &str = "34bf7a0ff419a2a775b9";
const KICK_BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DEFAULT_FALLBACK_KICK_BROKER_URL: &str = "https://comfy-companion-auth.comfygamerok.workers.dev";
const BUILTIN_KICK_BROKER_URL: &str = match option_env!("COMFY_KICK_BROKER_URL") {
    Some(s) => s,
    None => DEFAULT_FALLBACK_KICK_BROKER_URL,
};

pub fn default_kick_broker_url() -> &'static str {
    let env_val = BUILTIN_KICK_BROKER_URL.trim().trim_end_matches('/');
    if env_val.is_empty() {
        DEFAULT_FALLBACK_KICK_BROKER_URL
    } else {
        env_val
    }
}

pub fn normalize_broker_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let low = trimmed.to_ascii_lowercase();
    let is_https = low.starts_with("https://");
    let is_local_http = low.starts_with("http://127.0.0.1:")
        || low == "http://127.0.0.1"
        || low.starts_with("http://127.0.0.1/")
        || low.starts_with("http://localhost:")
        || low == "http://localhost"
        || low.starts_with("http://localhost/");
    if !is_https && !is_local_http {
        return Err(
            "La URL del Auth Broker debe usar https:// (o http://localhost / http://127.0.0.1 para pruebas locales)."
                .to_string(),
        );
    }
    let after_scheme = if is_https {
        &trimmed[8..]
    } else {
        &trimmed[7..]
    };
    let host_part = after_scheme.split('/').next().unwrap_or("").trim();
    if host_part.is_empty() || host_part.contains(' ') {
        return Err("La URL del Auth Broker no tiene un host válido.".to_string());
    }
    Ok(trimmed.to_string())
}

const KICK_COLORS: [&str; 6] = [
    "#53fc18", "#00f0ff", "#ff2a85", "#ffb800", "#a855f7", "#38bdf8",
];

enum KickTransport {
    Centrifugo { ws_url: String, token: String },
    Pusher { key: String, cluster: String },
}

struct KickPkcePending {
    verifier: String,
    client_id: String,
    redirect_uri: String,
    broker_url: Option<String>,
    created_at_ms: u64,
}

pub fn normalize_kick_slug(input: &str) -> String {
    let mut s = input.trim().to_string();
    if let Some(idx) = s.find('?') {
        s.truncate(idx);
    }
    if let Some(idx) = s.find('#') {
        s.truncate(idx);
    }
    let low = s.to_ascii_lowercase();
    let stripped = if let Some(rest) = low.strip_prefix("https://kick.com/") {
        rest
    } else if let Some(rest) = low.strip_prefix("http://kick.com/") {
        rest
    } else if let Some(rest) = low.strip_prefix("https://www.kick.com/") {
        rest
    } else if let Some(rest) = low.strip_prefix("http://www.kick.com/") {
        rest
    } else if let Some(rest) = low.strip_prefix("kick.com/") {
        rest
    } else if let Some(rest) = low.strip_prefix("www.kick.com/") {
        rest
    } else {
        low.as_str()
    };
    let clean = stripped
        .trim_matches('/')
        .trim_start_matches('@')
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .replace(' ', "_");
    clean
}

pub struct KickClient {
    state: Arc<AppState>,
    emotes: Arc<EmoteEngine>,
    chat_router: Arc<ChatRouter>,
    community: Arc<CommunityEngine>,
    active_ws: Mutex<Option<Arc<WinHttpWebSocket>>>,
    reconnect_now: AtomicBool,
    refresh_lock: Mutex<()>,
    pkce_states: Mutex<HashMap<String, KickPkcePending>>,
}

impl KickClient {
    pub fn new(
        state: Arc<AppState>,
        emotes: Arc<EmoteEngine>,
        chat_router: Arc<ChatRouter>,
        community: Arc<CommunityEngine>,
    ) -> Self {
        Self {
            state,
            emotes,
            chat_router,
            community,
            active_ws: Mutex::new(None),
            reconnect_now: AtomicBool::new(false),
            refresh_lock: Mutex::new(()),
            pkce_states: Mutex::new(HashMap::new()),
        }
    }

    pub fn spawn(self: &Arc<Self>) {
        let kc = Arc::clone(self);
        std::thread::Builder::new()
            .name("kick-realtime".to_string())
            .spawn(move || kc.run_loop())
            .ok();
    }

    pub fn reconnect(&self) {
        self.reconnect_now.store(true, Ordering::Release);
        let old_ws = self.active_ws.lock().ok().and_then(|mut g| g.take());
        if let Some(ws) = old_ws {
            ws.close();
        }
    }

    fn is_enabled(&self) -> bool {
        self.state
            .companion_snapshot()
            .pointer("/kickConfig/enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn sync_auth_flag(&self) {
        let has_token = self
            .state
            .companion_snapshot()
            .pointer("/kickAuth/accessToken")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        self.state.update_runtime_status(|st| {
            st.kick_authenticated = has_token;
        });
    }

    // ==================== OAUTH 2.1 + PKCE ====================
    pub fn build_broker_oauth_authorize_url(
        &self,
        broker_url_override: &str,
        redirect_host: &str,
    ) -> Result<Value, String> {
        let comp = self.state.companion_snapshot();
        let saved_broker = comp
            .pointer("/kickAuth/authBrokerUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let raw_broker = if !broker_url_override.trim().is_empty() {
            broker_url_override.trim()
        } else if !saved_broker.is_empty() {
            saved_broker.as_str()
        } else {
            default_kick_broker_url()
        };

        let clean_broker = normalize_broker_url(raw_broker)?;
        if clean_broker.is_empty() {
            return Err(
                "Primero ingresá la URL del Auth Broker (Cloudflare Worker) o usá la Opción 3 (App propia de Kick Developers)."
                    .to_string(),
            );
        }

        if !broker_url_override.trim().is_empty() {
            self.state.update_companion(&json!({
                "kickAuth": { "authBrokerUrl": clean_broker }
            }));
        }

        let host = if redirect_host.trim().eq_ignore_ascii_case("localhost") {
            "localhost"
        } else {
            "127.0.0.1"
        };
        let port = self.state.bound_port();
        let (verifier, challenge) = generate_pkce_pair();
        let state_param = random_token_base64url(24);
        let now = now_unix_ms();

        if let Ok(mut map) = self.pkce_states.lock() {
            map.retain(|_, v| now.saturating_sub(v.created_at_ms) < 15 * 60 * 1000);
            map.insert(
                state_param.clone(),
                KickPkcePending {
                    verifier,
                    client_id: String::new(),
                    redirect_uri: format!("http://{host}:{port}/auth/kick/callback"),
                    broker_url: Some(clean_broker.clone()),
                    created_at_ms: now,
                },
            );
        }

        let url = format!(
            "{clean_broker}/kick/login?host={}&port={port}&code_challenge={}&state={}&scope={}",
            percent_encode(host),
            percent_encode(&challenge),
            percent_encode(&state_param),
            percent_encode(KICK_SCOPES),
        );
        Ok(json!({
            "ok": true,
            "url": url,
            "mode": "broker",
            "brokerUrl": clean_broker
        }))
    }

    pub fn build_oauth_authorize_url(
        &self,
        client_id: &str,
        client_secret: &str,
        redirect_uri: &str,
    ) -> Result<Value, String> {
        let comp = self.state.companion_snapshot();
        let saved_id = comp
            .pointer("/kickAuth/clientId")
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
            return Err("Ingresá tu Client ID de Kick Developers primero.".to_string());
        }

        let mut auth_patch = Map::new();
        auth_patch.insert("clientId".to_string(), Value::String(clean_id.clone()));
        let sec = client_secret.trim();
        if !sec.is_empty() && sec != "***configured***" {
            auth_patch.insert("clientSecret".to_string(), Value::String(sec.to_string()));
        }
        self.state
            .update_companion(&json!({ "kickAuth": Value::Object(auth_patch) }));

        let clean_redirect = if redirect_uri.trim().is_empty() {
            format!(
                "http://localhost:{}/auth/kick/callback",
                self.state.bound_port()
            )
        } else {
            redirect_uri.trim().to_string()
        };

        let (verifier, challenge) = generate_pkce_pair();
        let state_param = random_token_base64url(24);
        let now = now_unix_ms();

        if let Ok(mut map) = self.pkce_states.lock() {
            map.retain(|_, v| now.saturating_sub(v.created_at_ms) < 15 * 60 * 1000);
            map.insert(
                state_param.clone(),
                KickPkcePending {
                    verifier,
                    client_id: clean_id.clone(),
                    redirect_uri: clean_redirect.clone(),
                    broker_url: None,
                    created_at_ms: now,
                },
            );
        }

        // Kick's NextJS authorize page rewrites the first occurrence of "127.0.0.1" to "localhost".
        let sacrificial_param = if clean_redirect.contains("127.0.0.1") {
            "redirect=127.0.0.1&"
        } else {
            ""
        };
        let url = format!(
            "{KICK_OAUTH_BASE}/oauth/authorize?response_type=code&client_id={}&{sacrificial_param}redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
            percent_encode(&clean_id),
            percent_encode(&clean_redirect),
            percent_encode(KICK_SCOPES),
            percent_encode(&challenge),
            percent_encode(&state_param)
        );
        Ok(json!({ "ok": true, "url": url, "mode": "direct", "redirectUri": clean_redirect }))
    }

    pub fn exchange_oauth_code(&self, code: &str, state_param: &str) -> Result<Value, String> {
        let clean_code = code.trim();
        let clean_state = state_param.trim();
        if clean_code.is_empty() || clean_state.is_empty() {
            return Err("Falta el código o estado OAuth de Kick.".to_string());
        }

        let pending = self
            .pkce_states
            .lock()
            .ok()
            .and_then(|mut map| map.remove(clean_state))
            .ok_or_else(|| "Estado OAuth de Kick inválido o expirado. Intenta iniciar sesión de nuevo.".to_string())?;

        let (token_url, form, auth_mode, broker_saved) = if let Some(broker) = pending.broker_url {
            let f = format!(
                "grant_type=authorization_code&code={}&code_verifier={}",
                percent_encode(clean_code),
                percent_encode(&pending.verifier)
            );
            (format!("{broker}/kick/token"), f, "broker", Some(broker))
        } else {
            let client_secret = self
                .state
                .companion_snapshot()
                .pointer("/kickAuth/clientSecret")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();

            let mut f = format!(
                "grant_type=authorization_code&client_id={}&redirect_uri={}&code={}&code_verifier={}",
                percent_encode(&pending.client_id),
                percent_encode(&pending.redirect_uri),
                percent_encode(clean_code),
                percent_encode(&pending.verifier)
            );
            if !client_secret.is_empty() {
                f.push_str(&format!("&client_secret={}", percent_encode(&client_secret)));
            }
            (format!("{KICK_OAUTH_BASE}/oauth/token"), f, "direct", None)
        };

        let resp = http_request(
            "POST",
            &token_url,
            &[
                ("Content-Type", "application/x-www-form-urlencoded"),
                ("Accept", "application/json"),
                ("User-Agent", KICK_BROWSER_UA),
            ],
            Some(form.as_bytes()),
            12_000,
        )?;
        let data: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
        if resp.status < 200 || resp.status >= 300 {
            let msg = data
                .get("error_description")
                .or_else(|| data.get("message"))
                .or_else(|| data.get("error"))
                .and_then(|v| v.as_str())
                .unwrap_or("Error intercambiando código OAuth de Kick");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }

        let access_token = data
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if access_token.is_empty() {
            return Err("Kick no devolvió access_token.".to_string());
        }
        let refresh_token = data
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let expires_in = data
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(7200);
        let expires_at_ms = now_unix_ms().saturating_add(expires_in.saturating_mul(1000));
        let scopes: Vec<Value> = data
            .get("scope")
            .and_then(|v| v.as_str())
            .map(|s| {
                s.split_whitespace()
                    .map(|p| Value::String(p.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let mut auth_patch = Map::new();
        auth_patch.insert("accessToken".to_string(), Value::String(access_token.clone()));
        auth_patch.insert("refreshToken".to_string(), Value::String(refresh_token));
        auth_patch.insert("expiresAtMs".to_string(), Value::from(expires_at_ms));
        auth_patch.insert("scopes".to_string(), Value::Array(scopes));
        auth_patch.insert("authMode".to_string(), Value::String(auth_mode.to_string()));
        if let Some(b) = broker_saved {
            auth_patch.insert("authBrokerUrl".to_string(), Value::String(b));
        }

        self.state.update_companion(&json!({
            "kickAuth": Value::Object(auth_patch)
        }));

        let user_info = self.hydrate_authenticated_user(&access_token)?;
        self.sync_auth_flag();
        self.emotes.spawn_load_all(Arc::clone(&self.state));
        self.reconnect();
        Ok(user_info)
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
            return Err("El Access Token de Kick está vacío.".to_string());
        }
        let mut auth_patch = Map::new();
        auth_patch.insert("accessToken".to_string(), Value::String(clean_tok.clone()));
        let rt = refresh_token.trim();
        if !rt.is_empty() && rt != "***configured***" {
            auth_patch.insert("refreshToken".to_string(), Value::String(rt.to_string()));
        }
        // Unknown expiry for manual tokens unless refreshed later
        auth_patch.insert("expiresAtMs".to_string(), Value::from(0u64));

        let user_info = self.hydrate_authenticated_user(&clean_tok)?;
        self.state
            .update_companion(&json!({ "kickAuth": Value::Object(auth_patch) }));
        self.sync_auth_flag();
        self.emotes.spawn_load_all(Arc::clone(&self.state));
        self.reconnect();
        Ok(user_info)
    }

    fn hydrate_authenticated_user(&self, token: &str) -> Result<Value, String> {
        let bearer = format!("Bearer {token}");
        let resp = http_request(
            "GET",
            &format!("{KICK_API_BASE}/public/v1/users"),
            &[("Authorization", &bearer), ("Accept", "application/json")],
            None,
            10_000,
        )?;
        let val: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
        if resp.status < 200 || resp.status >= 300 {
            let msg = val
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Token de Kick inválido o expirado");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }

        let user_obj = val
            .get("data")
            .and_then(|d| d.as_array())
            .and_then(|arr| arr.first())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let user_id = user_obj
            .get("user_id")
            .or_else(|| user_obj.get("id"))
            .map(value_to_string)
            .unwrap_or_default();
        let username = user_obj
            .get("name")
            .or_else(|| user_obj.get("username"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut slug = String::new();
        if let Ok(ch_resp) = http_request(
            "GET",
            &format!("{KICK_API_BASE}/public/v1/channels"),
            &[("Authorization", &bearer), ("Accept", "application/json")],
            None,
            10_000,
        ) {
            if ch_resp.status >= 200 && ch_resp.status < 300 {
                if let Ok(ch_val) = serde_json::from_slice::<Value>(&ch_resp.body) {
                    if let Some(ch_obj) = ch_val
                        .get("data")
                        .and_then(|d| d.as_array())
                        .and_then(|arr| arr.first())
                    {
                        slug = ch_obj
                            .get("slug")
                            .and_then(|v| v.as_str())
                            .map(normalize_kick_slug)
                            .unwrap_or_default();
                    }
                }
            }
        }
        if slug.is_empty() && !username.is_empty() {
            slug = normalize_kick_slug(&username);
        }

        let mut auth_patch = Map::new();
        if !user_id.is_empty() {
            auth_patch.insert("userId".to_string(), Value::String(user_id.clone()));
        }
        if !username.is_empty() {
            auth_patch.insert("username".to_string(), Value::String(username.clone()));
        }
        if !slug.is_empty() {
            auth_patch.insert("slug".to_string(), Value::String(slug.clone()));
        }

        let mut cfg_patch = Map::new();
        cfg_patch.insert("enabled".to_string(), Value::Bool(true));
        if !slug.is_empty() {
            cfg_patch.insert("channel".to_string(), Value::String(slug.clone()));
        }
        if !user_id.is_empty() {
            cfg_patch.insert("broadcasterUserId".to_string(), Value::String(user_id.clone()));
        }

        self.state.update_companion(&json!({
            "kickAuth": Value::Object(auth_patch),
            "kickConfig": Value::Object(cfg_patch)
        }));

        Ok(json!({
            "userId": user_id,
            "username": username,
            "slug": slug
        }))
    }

    #[allow(dead_code)]
    pub fn ensure_valid_access_token(&self) -> Result<String, String> {
        let _guard = self
            .refresh_lock
            .lock()
            .map_err(|_| "Lock de refresh Kick error".to_string())?;
        self.ensure_valid_access_token_locked(false)
    }

    fn ensure_valid_access_token_locked(&self, force_refresh: bool) -> Result<String, String> {
        let comp = self.state.companion_snapshot();
        let auth = comp.get("kickAuth");
        let access_token = auth
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if access_token.is_empty() {
            return Err("Primero conecta tu cuenta de Kick.".to_string());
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
        let auth_mode = auth
            .and_then(|a| a.get("authMode"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let saved_broker = auth
            .and_then(|a| a.get("authBrokerUrl"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let effective_broker = if !saved_broker.is_empty() {
            normalize_broker_url(&saved_broker).unwrap_or_default()
        } else {
            default_kick_broker_url().to_string()
        };

        let needs_refresh = force_refresh
            || (expires_at_ms > 0 && now_unix_ms().saturating_add(120_000) >= expires_at_ms);

        let use_broker = (auth_mode == "broker" && !effective_broker.is_empty())
            || (client_id.is_empty() && !effective_broker.is_empty());

        if !needs_refresh || refresh_token.is_empty() || (!use_broker && client_id.is_empty()) {
            return Ok(access_token);
        }

        let (token_url, form) = if use_broker {
            let f = format!(
                "grant_type=refresh_token&refresh_token={}",
                percent_encode(&refresh_token)
            );
            (format!("{effective_broker}/kick/token"), f)
        } else {
            let mut f = format!(
                "grant_type=refresh_token&client_id={}&refresh_token={}",
                percent_encode(&client_id),
                percent_encode(&refresh_token)
            );
            if !client_secret.is_empty() {
                f.push_str(&format!("&client_secret={}", percent_encode(&client_secret)));
            }
            (format!("{KICK_OAUTH_BASE}/oauth/token"), f)
        };

        let resp = http_request(
            "POST",
            &token_url,
            &[
                ("Content-Type", "application/x-www-form-urlencoded"),
                ("Accept", "application/json"),
                ("User-Agent", KICK_BROWSER_UA),
            ],
            Some(form.as_bytes()),
            12_000,
        )?;
        let data: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
        if resp.status < 200 || resp.status >= 300 {
            let msg = data
                .get("error_description")
                .or_else(|| data.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("Error renovando token de Kick");
            return Err(format!("{msg} (HTTP {})", resp.status));
        }

        let new_access = data
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if new_access.is_empty() {
            return Err("Kick no devolvió access_token al renovar.".to_string());
        }
        // Kick strictly rotates refresh tokens on every use — persist both atomically under refresh_lock.
        let new_refresh = data
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(refresh_token);
        let expires_in = data
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(7200);
        let new_expires_at = now_unix_ms().saturating_add(expires_in.saturating_mul(1000));

        self.state.update_companion(&json!({
            "kickAuth": {
                "accessToken": new_access,
                "refreshToken": new_refresh,
                "expiresAtMs": new_expires_at
            }
        }));
        Ok(new_access)
    }

    pub fn disconnect_auth(&self) {
        let comp = self.state.companion_snapshot();
        let token = comp
            .pointer("/kickAuth/accessToken")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !token.is_empty() {
            let body = format!("token={}&token_hint_type=access_token", percent_encode(&token));
            let _ = http_request(
                "POST",
                &format!("{KICK_OAUTH_BASE}/oauth/revoke"),
                &[
                    ("Content-Type", "application/x-www-form-urlencoded"),
                    ("User-Agent", KICK_BROWSER_UA),
                ],
                Some(body.as_bytes()),
                5_000,
            );
        }
        self.state.update_companion(&json!({
            "kickAuth": {
                "accessToken": "",
                "refreshToken": "",
                "expiresAtMs": 0,
                "authMode": "",
                "scopes": []
            }
        }));
        self.state.update_runtime_status(|st| {
            st.kick_authenticated = false;
        });
        self.reconnect();
    }

    // ==================== OFFICIAL API V1 / V2 ====================
    fn kick_api_call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            format!("{KICK_API_BASE}{path}")
        };
        let body_str = body.map(|b| b.to_string());

        for attempt in 0..2 {
            let token = {
                let _guard = self
                    .refresh_lock
                    .lock()
                    .map_err(|_| "Lock de refresh Kick error".to_string())?;
                self.ensure_valid_access_token_locked(attempt == 1)?
            };
            let bearer = format!("Bearer {token}");
            let resp = if let Some(ref b) = body_str {
                http_request(
                    method,
                    &url,
                    &[
                        ("Authorization", bearer.as_str()),
                        ("Content-Type", "application/json"),
                        ("Accept", "application/json"),
                    ],
                    Some(b.as_bytes()),
                    10_000,
                )?
            } else {
                http_request(
                    method,
                    &url,
                    &[
                        ("Authorization", bearer.as_str()),
                        ("Accept", "application/json"),
                    ],
                    None,
                    10_000,
                )?
            };
            if resp.status == 401 && attempt == 0 {
                let has_refresh = self
                    .state
                    .companion_snapshot()
                    .pointer("/kickAuth/refreshToken")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if has_refresh {
                    continue;
                }
            }
            let parsed: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| json!({}));
            if resp.status < 200 || resp.status >= 300 {
                let msg = parsed
                    .get("message")
                    .or_else(|| parsed.get("error"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Error de Kick API");
                return Err(format!("{msg} (HTTP {})", resp.status));
            }
            return Ok(parsed);
        }
        Err("No se pudo completar la petición a Kick API.".to_string())
    }

    pub fn get_channel_info(&self) -> Result<Value, String> {
        let comp = self.state.companion_snapshot();
        let slug = comp
            .pointer("/kickConfig/channel")
            .and_then(|v| v.as_str())
            .map(normalize_kick_slug)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                comp.pointer("/kickAuth/slug")
                    .and_then(|v| v.as_str())
                    .map(normalize_kick_slug)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let broadcaster_id = comp
            .pointer("/kickConfig/broadcasterUserId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                comp.pointer("/kickAuth/userId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("")
            .trim()
            .to_string();
        let has_token = comp
            .pointer("/kickAuth/accessToken")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);

        if has_token {
            let query = if !broadcaster_id.is_empty() {
                format!("/public/v1/channels?broadcaster_user_id={}", percent_encode(&broadcaster_id))
            } else if !slug.is_empty() {
                format!("/public/v1/channels?slug={}", percent_encode(&slug))
            } else {
                "/public/v1/channels".to_string()
            };
            if let Ok(val) = self.kick_api_call("GET", &query, None) {
                if let Some(ch) = val
                    .get("data")
                    .and_then(|d| d.as_array())
                    .and_then(|arr| arr.first())
                {
                    let is_live = ch
                        .pointer("/stream/is_live")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let viewers = ch
                        .pointer("/stream/viewer_count")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    self.state.update_runtime_status(|st| {
                        st.kick_live = is_live;
                        st.kick_viewers = viewers;
                    });
                    return Ok(json!({
                        "ok": true,
                        "authenticated": true,
                        "channel": {
                            "slug": ch.get("slug").and_then(|v| v.as_str()).unwrap_or(&slug),
                            "broadcaster_user_id": ch.get("broadcaster_user_id").map(value_to_string).unwrap_or(broadcaster_id),
                            "title": ch.get("stream_title").and_then(|v| v.as_str()).unwrap_or(""),
                            "category": {
                                "id": ch.pointer("/category/id").map(value_to_string).unwrap_or_default(),
                                "name": ch.pointer("/category/name").and_then(|v| v.as_str()).unwrap_or(""),
                                "thumbnail": ch.pointer("/category/thumbnail").and_then(|v| v.as_str()).unwrap_or("")
                            },
                            "custom_tags": ch.pointer("/stream/custom_tags").or_else(|| ch.get("custom_tags")).cloned().unwrap_or_else(|| json!([])),
                            "is_live": is_live,
                            "viewer_count": viewers
                        }
                    }));
                }
            }
        }

        if slug.is_empty() {
            return Err("Configurá el slug de tu canal de Kick primero.".to_string());
        }
        let pub_val = fetch_kick_public_channel(&slug)?;
        let is_live = pub_val
            .get("livestream")
            .map(|l| !l.is_null() && l.get("is_live").and_then(|v| v.as_bool()).unwrap_or(true))
            .unwrap_or(false);
        let viewers = pub_val
            .pointer("/livestream/viewer_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let title = pub_val
            .pointer("/livestream/session_title")
            .or_else(|| pub_val.pointer("/previous_livestreams/0/session_title"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let cat = pub_val
            .pointer("/livestream/categories/0")
            .or_else(|| pub_val.pointer("/recent_categories/0"));
        self.state.update_runtime_status(|st| {
            st.kick_live = is_live;
            st.kick_viewers = viewers;
        });

        Ok(json!({
            "ok": true,
            "authenticated": has_token,
            "channel": {
                "slug": pub_val.get("slug").and_then(|v| v.as_str()).unwrap_or(&slug),
                "broadcaster_user_id": pub_val.get("user_id").map(value_to_string).unwrap_or(broadcaster_id),
                "title": title,
                "category": {
                    "id": cat.and_then(|c| c.get("id")).map(value_to_string).unwrap_or_default(),
                    "name": cat.and_then(|c| c.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
                    "thumbnail": cat.and_then(|c| c.get("thumbnail").or_else(|| c.get("banner"))).and_then(|v| v.as_str()).unwrap_or("")
                },
                "custom_tags": pub_val.pointer("/livestream/tags").cloned().unwrap_or_else(|| json!([])),
                "is_live": is_live,
                "viewer_count": viewers
            }
        }))
    }

    pub fn search_categories(&self, query: &str) -> Result<Value, String> {
        let q = query.trim();
        let path_v2 = if q.is_empty() {
            "/public/v2/categories?limit=12".to_string()
        } else {
            format!("/public/v2/categories?name={}&limit=12", percent_encode(q))
        };
        let res = self.kick_api_call("GET", &path_v2, None).or_else(|_| {
            let path_v1 = format!("/public/v1/categories?q={}", percent_encode(q));
            self.kick_api_call("GET", &path_v1, None)
        })?;
        let categories: Vec<Value> = res
            .get("data")
            .and_then(|d| d.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        json!({
                            "id": item.get("id").map(value_to_string).unwrap_or_default(),
                            "name": item.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            "thumbnail": item.get("thumbnail").and_then(|v| v.as_str()).unwrap_or("")
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({ "ok": true, "categories": categories }))
    }

    pub fn update_channel_info(&self, body: &Value) -> Result<Value, String> {
        let mut patch = Map::new();
        if let Some(t) = body
            .get("title")
            .or_else(|| body.get("stream_title"))
            .and_then(|v| v.as_str())
        {
            let clean = t.trim();
            if !clean.is_empty() {
                patch.insert("stream_title".to_string(), Value::String(clean.chars().take(140).collect()));
            }
        }

        if let Some(cid_val) = body.get("category_id").or_else(|| body.get("categoryId")) {
            let parsed_id = cid_val
                .as_u64()
                .or_else(|| cid_val.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
            if let Some(id) = parsed_id {
                if id > 0 {
                    patch.insert("category_id".to_string(), Value::from(id));
                }
            }
        } else if let Some(cat_name) = body
            .get("categoryName")
            .or_else(|| body.get("game"))
            .and_then(|v| v.as_str())
        {
            let trimmed = cat_name.trim();
            if !trimmed.is_empty() {
                if let Ok(found) = self.search_categories(trimmed) {
                    if let Some(id) = found
                        .get("categories")
                        .and_then(|c| c.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|c| c.get("id"))
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        if id > 0 {
                            patch.insert("category_id".to_string(), Value::from(id));
                        }
                    }
                }
            }
        }

        if let Some(tags_arr) = body
            .get("custom_tags")
            .or_else(|| body.get("tags"))
            .and_then(|v| v.as_array())
        {
            let tags: Vec<Value> = tags_arr
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .take(10)
                .map(|s| Value::String(s.chars().take(32).collect()))
                .collect();
            patch.insert("custom_tags".to_string(), Value::Array(tags));
        }

        if patch.is_empty() {
            return Err("No hay cambios válidos para actualizar en Kick.".to_string());
        }

        let _ = self.kick_api_call("PATCH", "/public/v1/channels", Some(&Value::Object(patch)))?;
        self.get_channel_info().or_else(|_| Ok(json!({ "ok": true })))
    }

    pub fn send_chat_message(&self, text: &str) -> Result<(), String> {
        let comp = self.state.companion_snapshot();
        let uid = comp
            .pointer("/kickConfig/broadcasterUserId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                comp.pointer("/kickAuth/userId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| "Falta el Broadcaster User ID de Kick para enviar mensajes.".to_string())?;

        let clean: String = text
            .replace(['\r', '\n'], " ")
            .trim()
            .chars()
            .take(500)
            .collect();
        if clean.is_empty() {
            return Err("El mensaje para Kick está vacío.".to_string());
        }

        let payload = json!({
            "broadcaster_user_id": uid,
            "content": clean,
            "type": "user"
        });
        let _ = self.kick_api_call("POST", "/public/v1/chat", Some(&payload))?;
        Ok(())
    }

    pub fn ban_or_timeout_user(
        &self,
        target_user_id: u64,
        duration_minutes: Option<u64>,
        reason: &str,
    ) -> Result<Value, String> {
        let comp = self.state.companion_snapshot();
        let broadcaster_id = comp
            .pointer("/kickConfig/broadcasterUserId")
            .and_then(|v| v.as_str())
            .or_else(|| comp.pointer("/kickAuth/userId").and_then(|v| v.as_str()))
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| "Falta el Broadcaster User ID de Kick.".to_string())?;
        let mut payload = Map::new();
        payload.insert("broadcaster_user_id".to_string(), Value::from(broadcaster_id));
        payload.insert("user_id".to_string(), Value::from(target_user_id));
        if let Some(d) = duration_minutes {
            if d > 0 {
                payload.insert("duration".to_string(), Value::from(d));
            }
        }
        let clean_reason = reason.trim();
        if !clean_reason.is_empty() {
            payload.insert("reason".to_string(), Value::String(clean_reason.to_string()));
        }
        self.kick_api_call("POST", "/public/v1/moderation/bans", Some(&Value::Object(payload)))
    }

    #[allow(dead_code)]
    pub fn delete_chat_message(&self, message_id: &str) -> Result<Value, String> {
        let clean = message_id.trim();
        if clean.is_empty() {
            return Err("message_id vacío".to_string());
        }
        self.kick_api_call("DELETE", &format!("/public/v1/chat/{}", percent_encode(clean)), None)
    }

    // ==================== SELF-HEALING REALTIME LOOP ====================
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
        let backoffs_ms = [3_000u64, 6_000, 15_000, 30_000];
        let mut attempt = 0usize;

        while !self.state.is_shutdown() {
            self.reconnect_now.store(false, Ordering::Release);
            self.sync_auth_flag();

            if !self.is_enabled() {
                self.state.update_runtime_status(|st| {
                    st.kick_connected = false;
                    st.kick_live = false;
                    st.kick_viewers = 0;
                    st.kick_transport.clear();
                    st.kick_error.clear();
                });
                self.sleep_interruptible(2_000);
                continue;
            }

            let comp = self.state.companion_snapshot();
            let slug = comp
                .pointer("/kickConfig/channel")
                .and_then(|v| v.as_str())
                .map(normalize_kick_slug)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    comp.pointer("/kickAuth/slug")
                        .and_then(|v| v.as_str())
                        .map(normalize_kick_slug)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_default();
            let mut channel_id = comp
                .pointer("/kickConfig/channelId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut chatroom_id = comp
                .pointer("/kickConfig/chatroomId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut broadcaster_uid = comp
                .pointer("/kickConfig/broadcasterUserId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let custom_pusher_key = comp
                .pointer("/kickConfig/pusherKey")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let custom_cluster = comp
                .pointer("/kickConfig/pusherCluster")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("us2")
                .trim()
                .to_string();

            if slug.is_empty() && chatroom_id.is_empty() {
                self.state.update_runtime_status(|st| {
                    st.kick_connected = false;
                    st.kick_transport.clear();
                    st.kick_error = "Ingresá el slug de tu canal de Kick en Configuración.".to_string();
                });
                self.sleep_interruptible(3_000);
                continue;
            }

            // Step A: Discover channel IDs & live status via v2 public endpoint when slug is set
            let prev_buid = broadcaster_uid.clone();
            if !slug.is_empty() && (chatroom_id.is_empty() || channel_id.is_empty() || broadcaster_uid.is_empty() || attempt == 0) {
                match fetch_kick_public_channel(&slug) {
                    Ok(pub_ch) => {
                        let new_ch_id = pub_ch.get("id").map(value_to_string).unwrap_or_default();
                        let new_uid = pub_ch.get("user_id").map(value_to_string).unwrap_or_default();
                        let new_cr_id = pub_ch
                            .pointer("/chatroom/id")
                            .map(value_to_string)
                            .unwrap_or_default();
                        let is_live = pub_ch
                            .get("livestream")
                            .map(|l| !l.is_null() && l.get("is_live").and_then(|v| v.as_bool()).unwrap_or(true))
                            .unwrap_or(false);
                        let viewers = pub_ch
                            .pointer("/livestream/viewer_count")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);

                        let mut cfg_patch = Map::new();
                        if !new_ch_id.is_empty() && new_ch_id != channel_id {
                            channel_id = new_ch_id.clone();
                            cfg_patch.insert("channelId".to_string(), Value::String(new_ch_id));
                        }
                        if !new_uid.is_empty() && new_uid != broadcaster_uid {
                            broadcaster_uid = new_uid.clone();
                            cfg_patch.insert("broadcasterUserId".to_string(), Value::String(new_uid));
                        }
                        if !new_cr_id.is_empty() && new_cr_id != chatroom_id {
                            chatroom_id = new_cr_id.clone();
                            cfg_patch.insert("chatroomId".to_string(), Value::String(new_cr_id));
                        }
                        if !cfg_patch.is_empty() {
                            self.state.update_companion(&json!({ "kickConfig": Value::Object(cfg_patch) }));
                        }
                        if !broadcaster_uid.is_empty() && broadcaster_uid != prev_buid {
                            self.emotes.spawn_load_all(Arc::clone(&self.state));
                        }
                        self.state.update_runtime_status(|st| {
                            st.kick_live = is_live;
                            st.kick_viewers = viewers;
                            st.kick_error.clear();
                        });
                    }
                    Err(e) if chatroom_id.is_empty() => {
                        self.state.update_runtime_status(|st| {
                            st.kick_connected = false;
                            st.kick_error = format!("No se pudo resolver el canal de Kick '{slug}': {e}");
                        });
                        let delay = backoffs_ms[attempt.min(backoffs_ms.len() - 1)];
                        attempt = attempt.saturating_add(1);
                        self.sleep_interruptible(delay);
                        continue;
                    }
                    Err(_) => {}
                }
            }

            if chatroom_id.is_empty() {
                self.state.update_runtime_status(|st| {
                    st.kick_connected = false;
                    st.kick_error = "No se encontró chatroomId para Kick (podés ingresarlo manualmente en Configuración).".to_string();
                });
                let delay = backoffs_ms[attempt.min(backoffs_ms.len() - 1)];
                attempt = attempt.saturating_add(1);
                self.sleep_interruptible(delay);
                continue;
            }

            // Step B: Negotiate transport (Centrifugo preferred, Pusher fallback)
            let transport = if !custom_pusher_key.is_empty() {
                KickTransport::Pusher {
                    key: custom_pusher_key.clone(),
                    cluster: custom_cluster.clone(),
                }
            } else {
                negotiate_realtime_transport(&channel_id, &custom_cluster)
            };

            let connected_ok = match transport {
                KickTransport::Centrifugo { ws_url, token } => {
                    match self.run_centrifugo_session(&ws_url, &token, &chatroom_id, &channel_id) {
                        Ok(()) => true,
                        Err(err) => {
                            // Try rotated Pusher fallback if Centrifugo failed
                            let fallback_err = self
                                .run_pusher_session(
                                    KICK_DEFAULT_PUSHER_KEY,
                                    &custom_cluster,
                                    &chatroom_id,
                                    &channel_id,
                                )
                                .err();
                            if let Some(fe) = fallback_err {
                                self.state.update_runtime_status(|st| {
                                    st.kick_connected = false;
                                    st.kick_error = format!("Kick realtime falló (Centrifugo: {err}; Pusher: {fe})");
                                });
                                false
                            } else {
                                true
                            }
                        }
                    }
                }
                KickTransport::Pusher { key, cluster } => {
                    match self.run_pusher_session(&key, &cluster, &chatroom_id, &channel_id) {
                        Ok(()) => true,
                        Err(err) => {
                            self.state.update_runtime_status(|st| {
                                st.kick_connected = false;
                                st.kick_error = err;
                            });
                            false
                        }
                    }
                }
            };

            self.state.update_runtime_status(|st| {
                st.kick_connected = false;
            });

            if self.state.is_shutdown() {
                break;
            }
            if self.reconnect_now.load(Ordering::Acquire) {
                attempt = 0;
                continue;
            }
            if connected_ok {
                attempt = 0;
                self.sleep_interruptible(2_000);
            } else {
                let delay = backoffs_ms[attempt.min(backoffs_ms.len() - 1)];
                attempt = attempt.saturating_add(1);
                self.sleep_interruptible(delay);
            }
        }
    }

    fn run_centrifugo_session(
        &self,
        ws_url: &str,
        token: &str,
        chatroom_id: &str,
        channel_id: &str,
    ) -> Result<(), String> {
        let ws = Arc::new(WinHttpWebSocket::connect_with_headers_and_timeout(
            ws_url,
            &[
                ("Origin", "https://kick.com"),
                ("User-Agent", KICK_BROWSER_UA),
            ],
            45_000,
        )?);
        if let Ok(mut g) = self.active_ws.lock() {
            *g = Some(Arc::clone(&ws));
        }

        let connect_cmd = if token.is_empty() {
            json!({ "connect": { "name": "js" }, "id": 1 })
        } else {
            json!({ "connect": { "token": token, "name": "js" }, "id": 1 })
        };
        ws.send_text(&connect_cmd.to_string())?;
        ws.send_text(
            &json!({
                "subscribe": { "channel": format!("chatrooms.{chatroom_id}.v2"), "flag": 1 },
                "id": 2
            })
            .to_string(),
        )?;
        if !channel_id.is_empty() {
            ws.send_text(
                &json!({
                    "subscribe": { "channel": format!("channel.{channel_id}"), "flag": 1 },
                    "id": 3
                })
                .to_string(),
            )?;
        }

        self.state.update_runtime_status(|st| {
            st.kick_connected = true;
            st.kick_transport = "centrifugo".to_string();
            st.kick_error.clear();
        });

        while !self.state.is_shutdown() && !self.reconnect_now.load(Ordering::Acquire) {
            match ws.recv_text() {
                Ok(Some(raw)) => {
                    for line in raw.lines() {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed == "{}" {
                            let _ = ws.send_text("{}");
                            continue;
                        }
                        if let Ok(frame) = serde_json::from_str::<Value>(trimmed) {
                            if let Some((ev_name, data)) = extract_centrifugo_event(&frame) {
                                self.handle_kick_event(&ev_name, &data);
                            }
                        }
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }

        self.clear_active_ws(&ws);
        Ok(())
    }

    fn run_pusher_session(
        &self,
        key: &str,
        cluster: &str,
        chatroom_id: &str,
        channel_id: &str,
    ) -> Result<(), String> {
        let ws_url = format!(
            "wss://ws-{cluster}.pusher.com/app/{key}?protocol=7&client=js&version=8.4.0&flash=false"
        );
        let ws = Arc::new(WinHttpWebSocket::connect_with_headers_and_timeout(
            &ws_url,
            &[
                ("Origin", "https://kick.com"),
                ("User-Agent", KICK_BROWSER_UA),
            ],
            45_000,
        )?);
        if let Ok(mut g) = self.active_ws.lock() {
            *g = Some(Arc::clone(&ws));
        }

        let sub_chat = json!({
            "event": "pusher:subscribe",
            "data": { "auth": "", "channel": format!("chatrooms.{chatroom_id}.v2") }
        });
        ws.send_text(&sub_chat.to_string())?;
        if !channel_id.is_empty() {
            let sub_ch = json!({
                "event": "pusher:subscribe",
                "data": { "auth": "", "channel": format!("channel.{channel_id}") }
            });
            ws.send_text(&sub_ch.to_string())?;
        }

        self.state.update_runtime_status(|st| {
            st.kick_connected = true;
            st.kick_transport = "pusher".to_string();
            st.kick_error.clear();
        });

        let mut fatal_err: Option<String> = None;
        while !self.state.is_shutdown() && !self.reconnect_now.load(Ordering::Acquire) {
            match ws.recv_text() {
                Ok(Some(raw)) => {
                    if let Ok(frame) = serde_json::from_str::<Value>(&raw) {
                        let ev_name = frame.get("event").and_then(|v| v.as_str()).unwrap_or("");
                        match ev_name {
                            "pusher:ping" => {
                                let _ = ws.send_text(r#"{"event":"pusher:pong","data":{}}"#);
                            }
                            "pusher:error" => {
                                let err_data = normalize_data_value(frame.get("data"));
                                let code = err_data
                                    .get("code")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(0);
                                let msg = err_data
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Error Pusher");
                                if code == 4001 || code == 4004 {
                                    fatal_err = Some(format!("Pusher error {code}: {msg} (re-negociando transporte)"));
                                    break;
                                }
                            }
                            "pusher:connection_established" | "pusher_internal:subscription_succeeded" => {}
                            "" => {}
                            other => {
                                let data = normalize_data_value(frame.get("data"));
                                self.handle_kick_event(other, &data);
                            }
                        }
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }

        self.clear_active_ws(&ws);
        if let Some(err) = fatal_err {
            Err(err)
        } else {
            Ok(())
        }
    }

    fn clear_active_ws(&self, ws: &Arc<WinHttpWebSocket>) {
        if let Ok(mut g) = self.active_ws.lock() {
            if let Some(cur) = g.as_ref() {
                if Arc::ptr_eq(cur, ws) {
                    *g = None;
                }
            }
        }
    }

    // ==================== EVENT PARSER ====================
    pub(crate) fn handle_kick_event(&self, event_name: &str, data_val: &Value) {
        let data = normalize_data_value(Some(data_val));
        let short_name = event_name
            .rsplit('\\')
            .next()
            .unwrap_or(event_name)
            .trim();

        match short_name {
            "ChatMessageEvent" => {
                let Some(msg) = extract_kick_chat_msg(&data, &self.emotes, &self.state) else {
                    return;
                };
                self.chat_router.handle_incoming(msg);
            }
            "SubscriptionEvent" => {
                let user = data
                    .get("username")
                    .or_else(|| data.pointer("/sender/username"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("KickSubscriber");
                let months = data.get("months").and_then(|v| v.as_u64()).unwrap_or(1);
                let ev_type = if months >= 2 { "resub" } else { "sub" };
                self.state.dispatch_alert(
                    json!({
                        "type": ev_type,
                        "platform": "kick",
                        "user": user,
                        "tier": "Kick Sub",
                        "months": months,
                        "message": ""
                    }),
                    true,
                );
            }
            "GiftedSubscriptionsEvent" | "LuckyUsersWhoGotGiftSubscriptionsEvent" => {
                let gifter = data
                    .get("gifter_username")
                    .or_else(|| data.get("username"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Anónimo");
                let count = data
                    .get("gifted_usernames")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len() as u64)
                    .or_else(|| data.get("quantity").and_then(|v| v.as_u64()))
                    .or_else(|| data.get("count").and_then(|v| v.as_u64()))
                    .unwrap_or(1)
                    .max(1);
                self.state.dispatch_alert(
                    json!({
                        "type": "giftsub",
                        "platform": "kick",
                        "user": gifter,
                        "count": count,
                        "message": ""
                    }),
                    true,
                );
            }
            "FollowersUpdated" | "FollowEvent" => {
                if let Some(count) = data
                    .get("followersCount")
                    .or_else(|| data.get("followers_count"))
                    .and_then(|v| v.as_i64())
                {
                    if count > 0 {
                        self.state.update_companion(&json!({
                            "followGoal": { "current": count }
                        }));
                        let labels = self.state.labels_payload();
                        self.state.ws_hub.broadcast("label:update", labels);
                    }
                }
                if let Some(user) = data
                    .get("username")
                    .or_else(|| data.pointer("/follower/username"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    self.state.dispatch_alert(
                        json!({
                            "type": "follow",
                            "platform": "kick",
                            "user": user,
                            "message": ""
                        }),
                        true,
                    );
                }
            }
            "StreamHostEvent" | "ChatroomHostEvent" => {
                let host = data
                    .get("host_username")
                    .or_else(|| data.get("username"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("KickStreamer");
                let viewers = data
                    .get("number_viewers")
                    .or_else(|| data.get("viewers"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                self.state.dispatch_alert(
                    json!({
                        "type": "raid",
                        "platform": "kick",
                        "user": host,
                        "viewers": viewers,
                        "message": ""
                    }),
                    true,
                );
            }
            "KicksGifted" | "KicksGiftedEvent" => {
                let sender = data
                    .pointer("/sender/username")
                    .or_else(|| data.get("username"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Anónimo");
                let amount = data
                    .pointer("/gift/amount")
                    .or_else(|| data.get("amount"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                let msg = data
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                self.state.dispatch_alert(
                    json!({
                        "type": "cheer",
                        "platform": "kick",
                        "user": sender,
                        "bits": amount,
                        "amountDisplay": format!("{amount} KICKs"),
                        "message": msg
                    }),
                    true,
                );
            }
            "RewardRedeemedEvent" | "ChannelRewardRedemption" => {
                let user = data
                    .get("username")
                    .or_else(|| data.pointer("/user/username"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Viewer");
                let reward = data
                    .get("reward_title")
                    .or_else(|| data.pointer("/reward/title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Recompensa");
                let msg = data
                    .get("user_input")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let cost = data
                    .pointer("/reward/cost")
                    .or_else(|| data.get("cost"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                self.state.dispatch_alert(
                    json!({
                        "type": "redemption",
                        "platform": "kick",
                        "user": user,
                        "rewardTitle": reward,
                        "cost": cost,
                        "message": msg
                    }),
                    true,
                );
                if let Some(reply) = self.community.on_channel_point_redemption(user, reward) {
                    self.chat_router.broadcast_bot_reply(Some("kick"), &reply);
                }
            }
            "MessageDeletedEvent" => {
                if let Some(id) = data
                    .pointer("/message/id")
                    .or_else(|| data.get("id"))
                    .and_then(|v| v.as_str())
                {
                    self.state.ws_hub.broadcast("chat:delete", json!({ "id": id }));
                }
            }
            "UserBannedEvent" => {
                if let Some(u) = data
                    .pointer("/user/slug")
                    .or_else(|| data.pointer("/user/username"))
                    .or_else(|| data.get("username"))
                    .and_then(|v| v.as_str())
                {
                    let clean = u.trim().to_ascii_lowercase();
                    if !clean.is_empty() {
                        self.state.clear_recent_chat_scoped(Some("kick"), Some(&clean));
                        self.state
                            .ws_hub
                            .broadcast("chat:clear", json!({ "platform": "kick", "username": clean }));
                    }
                }
            }
            "ChatroomClearEvent" => {
                self.state.clear_recent_chat_scoped(Some("kick"), None);
                self.state
                    .ws_hub
                    .broadcast("chat:clear", json!({ "platform": "kick" }));
            }
            _ => {}
        }
    }
}

impl PlatformChatSender for KickClient {
    fn send_message(&self, text: &str) -> Result<(), String> {
        self.send_chat_message(text)
    }

    fn is_send_ready(&self) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let comp = self.state.companion_snapshot();
        let has_tok = comp
            .pointer("/kickAuth/accessToken")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let has_uid = comp
            .pointer("/kickConfig/broadcasterUserId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                comp.pointer("/kickAuth/userId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .is_some();
        has_tok && has_uid
    }
}

fn fetch_kick_public_channel(slug: &str) -> Result<Value, String> {
    let url = format!("https://kick.com/api/v2/channels/{}", percent_encode(slug));
    let resp = http_request(
        "GET",
        &url,
        &[
            ("Accept", "application/json"),
            ("User-Agent", KICK_BROWSER_UA),
            ("Referer", "https://kick.com/"),
        ],
        None,
        10_000,
    )?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(format!("HTTP {}", resp.status));
    }
    serde_json::from_slice(&resp.body).map_err(|_| "Respuesta JSON inválida de Kick v2".to_string())
}

fn negotiate_realtime_transport(channel_id: &str, default_cluster: &str) -> KickTransport {
    let client_id = generate_uuid_v4();
    let body = json!({
        "client": { "id": client_id, "type": "web" },
        "capabilities": {
            "accepted_providers": [
                { "provider": "pusher" },
                { "provider": "centrifugo" }
            ]
        }
    })
    .to_string();

    let urls = if !channel_id.is_empty() {
        vec![
            format!("https://web.kick.com/api/v1/realtime/channels/{channel_id}/chat/connection"),
            "https://web.kick.com/api/v1/realtime/connection".to_string(),
        ]
    } else {
        vec!["https://web.kick.com/api/v1/realtime/connection".to_string()]
    };

    for url in urls {
        if let Ok(resp) = http_request(
            "POST",
            &url,
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("Origin", "https://kick.com"),
                ("Referer", "https://kick.com/"),
                ("User-Agent", KICK_BROWSER_UA),
            ],
            Some(body.as_bytes()),
            8_000,
        ) {
            if resp.status >= 200 && resp.status < 300 {
                if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                    let provider = val
                        .pointer("/data/provider")
                        .or_else(|| val.get("provider"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let ws_url = val
                        .pointer("/data/url")
                        .or_else(|| val.pointer("/data/endpoint"))
                        .or_else(|| val.get("url"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();

                    if provider == "centrifugo" || ws_url.contains("realtime.") || ws_url.contains("centrifugo") {
                        let resolved_url = if !ws_url.is_empty() {
                            ws_url
                        } else {
                            "wss://realtime.us-east-1.platform.kick.com/connection/websocket".to_string()
                        };
                        let token = val
                            .pointer("/data/token")
                            .or_else(|| val.get("token"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| fetch_centrifugo_token(&client_id));
                        return KickTransport::Centrifugo {
                            ws_url: resolved_url,
                            token,
                        };
                    }

                    if provider == "pusher" {
                        let key = val
                            .pointer("/data/key")
                            .or_else(|| val.pointer("/data/app_key"))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(KICK_DEFAULT_PUSHER_KEY)
                            .to_string();
                        let cluster = val
                            .pointer("/data/cluster")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(default_cluster)
                            .to_string();
                        return KickTransport::Pusher { key, cluster };
                    }
                }
            }
        }
    }

    // Default to Kick's Centrifugo endpoint with optional auth token, which falls back to Pusher on error
    let token = fetch_centrifugo_token(&client_id);
    KickTransport::Centrifugo {
        ws_url: "wss://realtime.us-east-1.platform.kick.com/connection/websocket".to_string(),
        token,
    }
}

fn fetch_centrifugo_token(client_id: &str) -> String {
    let body = json!({ "client": { "id": client_id, "type": "web" } }).to_string();
    if let Ok(resp) = http_request(
        "POST",
        "https://web.kick.com/api/v1/realtime/auth/connection",
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("Origin", "https://kick.com"),
            ("Referer", "https://kick.com/"),
            ("User-Agent", KICK_BROWSER_UA),
        ],
        Some(body.as_bytes()),
        8_000,
    ) {
        if resp.status >= 200 && resp.status < 300 {
            if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                if let Some(tok) = val
                    .pointer("/data/token")
                    .or_else(|| val.get("token"))
                    .and_then(|v| v.as_str())
                {
                    return tok.to_string();
                }
            }
        }
    }
    String::new()
}

fn normalize_data_value(data_opt: Option<&Value>) -> Value {
    match data_opt {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({})),
        Some(other) => other.clone(),
        None => json!({}),
    }
}

pub(crate) fn extract_centrifugo_event(frame: &Value) -> Option<(String, Value)> {
    let pub_data = frame.pointer("/push/pub/data")?;
    let unwrapped = normalize_data_value(Some(pub_data));
    if let Some(ev) = unwrapped.get("event").and_then(|v| v.as_str()) {
        let inner = if unwrapped.get("data").is_some() {
            normalize_data_value(unwrapped.get("data"))
        } else {
            unwrapped.clone()
        };
        return Some((ev.to_string(), inner));
    }
    if unwrapped.get("content").is_some() && unwrapped.get("sender").is_some() {
        return Some(("ChatMessageEvent".to_string(), unwrapped));
    }
    None
}

pub(crate) fn parse_kick_badges(raw_badges: Option<&Value>) -> Value {
    let mut out = Vec::new();
    let Some(arr) = raw_badges.and_then(|v| v.as_array()) else {
        return Value::Array(out);
    };
    for b in arr {
        let btype = b
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if btype.is_empty() {
            continue;
        }
        let mapped = match btype.as_str() {
            "broadcaster" => Some(("broadcaster", "STREAMER", "👑")),
            "moderator" => Some(("moderator", "MOD", "⚔️")),
            "staff" => Some(("staff", "STAFF", "🛡️")),
            "vip" => Some(("vip", "VIP", "💎")),
            "verified" => Some(("verified", "VERIF", "✔️")),
            "sub_gifter" => Some(("sub_gifter", "GIFTER", "🎁")),
            "subscriber" => Some(("subscriber", "SUB", "⭐")),
            "founder" => Some(("founder", "FOUNDER", "🏆")),
            "og" => Some(("og", "OG", "🔥")),
            _ => None,
        };
        if let Some((ty, label, icon)) = mapped {
            out.push(json!({ "type": ty, "label": label, "icon": icon }));
        }
    }
    Value::Array(out)
}

pub(crate) fn extract_kick_chat_msg(
    data: &Value,
    emotes: &EmoteEngine,
    state: &AppState,
) -> Option<IncomingChatMsg> {
    let content = data.get("content").and_then(|v| v.as_str())?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    let id = data
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| format!("kick-{s}"))
        .unwrap_or_else(|| format!("kick-{}", now_unix_ms()));
    let display_name = data
        .pointer("/sender/username")
        .and_then(|v| v.as_str())
        .unwrap_or("KickViewer")
        .to_string();
    let username = data
        .pointer("/sender/slug")
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| display_name.to_ascii_lowercase());
    let color = data
        .pointer("/sender/identity/color")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with('#') && s.len() >= 4)
        .map(|s| s.to_string())
        .unwrap_or_else(|| pick_kick_color(&username));
    let badges = parse_kick_badges(data.pointer("/sender/identity/badges"));
    let tokens = emotes.tokenize_kick(trimmed, state);

    Some(IncomingChatMsg {
        id,
        platform: "kick".to_string(),
        username,
        display_name,
        color,
        badges,
        raw_text: trimmed.to_string(),
        tokens,
        is_action: false,
        is_first_message: false,
        is_highlight: false,
    })
}

fn pick_kick_color(name: &str) -> String {
    let sum: usize = name.bytes().map(|b| b as usize).sum();
    KICK_COLORS[sum % KICK_COLORS.len()].to_string()
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_hub::WsHub;
    use std::path::PathBuf;

    fn test_kick_client() -> KickClient {
        let dir = std::env::temp_dir().join(format!("comfy_kick_test_{}", now_unix_ms()));
        let ws = Arc::new(WsHub::new());
        let state = Arc::new(AppState::load(dir, PathBuf::new(), Vec::new(), ws));
        let emotes = Arc::new(EmoteEngine::new());
        let community = Arc::new(CommunityEngine::new(Arc::clone(&state)));
        let router = Arc::new(ChatRouter::new(
            Arc::clone(&state),
            Arc::clone(&emotes),
            Arc::clone(&community),
        ));
        KickClient::new(state, emotes, router, community)
    }

    #[test]
    fn test_normalize_kick_slug() {
        assert_eq!(normalize_kick_slug("https://kick.com/ComfyGamers"), "comfygamers");
        assert_eq!(normalize_kick_slug("http://www.kick.com/my_channel/videos?x=1"), "my_channel");
        assert_eq!(normalize_kick_slug("@SomeStreamer"), "somestreamer");
        assert_eq!(normalize_kick_slug("kick.com/TestUser#chat"), "testuser");
    }

    #[test]
    fn test_parse_kick_badges() {
        let raw = json!([
            { "type": "broadcaster" },
            { "type": "moderator" },
            { "type": "og" },
            { "type": "verified" },
            { "type": "unknown_badge" }
        ]);
        let parsed = parse_kick_badges(Some(&raw));
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 4);
        assert_eq!(arr[0]["type"], json!("broadcaster"));
        assert_eq!(arr[1]["type"], json!("moderator"));
        assert_eq!(arr[2]["type"], json!("og"));
        assert_eq!(arr[3]["type"], json!("verified"));
    }

    #[test]
    fn test_handle_kick_events_pusher_and_centrifugo() {
        let kc = test_kick_client();

        // Pusher-style stringified chat message with Kick emote
        let pusher_chat = json!(r##"{"id":"m1","content":"Buen stream [emote:37226:KEKW]","sender":{"username":"KickFan","slug":"kickfan","identity":{"color":"#53fc18","badges":[{"type":"subscriber"}]}}}"##);
        kc.handle_kick_event(r"App\Events\ChatMessageEvent", &pusher_chat);
        let recent = kc.state.recent_chat_snapshot();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0]["platform"], json!("kick"));
        assert_eq!(recent[0]["id"], json!("kick-m1"));
        assert!(recent[0]["tokens"].as_array().unwrap().iter().any(|t| t["provider"] == json!("kick")));

        // Centrifugo push envelope
        let cent_frame = json!({
            "push": {
                "channel": "chatrooms.123.v2",
                "pub": {
                    "data": {
                        "event": "App\\Events\\ChatMessageEvent",
                        "data": "{\"id\":\"m2\",\"content\":\"hola\",\"sender\":{\"username\":\"OtroFan\",\"slug\":\"otrofan\"}}"
                    }
                }
            }
        });
        let (ev_name, ev_data) = extract_centrifugo_event(&cent_frame).unwrap();
        kc.handle_kick_event(&ev_name, &ev_data);
        assert_eq!(kc.state.recent_chat_snapshot().len(), 2);

        // Sub, giftsub, host, kicks gifted
        kc.handle_kick_event("App\\Events\\SubscriptionEvent", &json!({ "username": "SubUser", "months": 3 }));
        kc.handle_kick_event(
            "App\\Events\\GiftedSubscriptionsEvent",
            &json!({ "gifter_username": "BigGifter", "gifted_usernames": ["a", "b", "c"] }),
        );
        kc.handle_kick_event(
            "App\\Events\\StreamHostEvent",
            &json!({ "host_username": "RaiderKick", "number_viewers": 18 }),
        );
        kc.handle_kick_event(
            "App\\Events\\KicksGifted",
            &json!({ "sender": { "username": "Generous" }, "gift": { "amount": 500 }, "message": "gg!" }),
        );

        let hist = kc.state.companion_snapshot()["eventHistory"].as_array().unwrap().clone();
        assert_eq!(hist.len(), 4);
        assert_eq!(hist[0]["type"], json!("cheer"));
        assert_eq!(hist[0]["amountDisplay"], json!("500 KICKs"));
        assert_eq!(hist[0]["platform"], json!("kick"));
        assert_eq!(hist[1]["type"], json!("raid"));
        assert_eq!(hist[1]["viewers"], json!(18));
        assert_eq!(hist[2]["type"], json!("giftsub"));
        assert_eq!(hist[2]["count"], json!(3));
        assert_eq!(hist[3]["type"], json!("resub"));
        assert_eq!(hist[3]["months"], json!(3));

        // Deletion event compiles & runs cleanly
        kc.handle_kick_event("App\\Events\\MessageDeletedEvent", &json!({ "message": { "id": "m2" } }));
    }

    #[test]
    fn test_normalize_broker_url() {
        assert_eq!(normalize_broker_url("").unwrap(), "");
        assert_eq!(
            normalize_broker_url("  https://comfy-auth.example.workers.dev/// ").unwrap(),
            "https://comfy-auth.example.workers.dev"
        );
        assert_eq!(
            normalize_broker_url("http://127.0.0.1:8787/").unwrap(),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            normalize_broker_url("http://localhost:8787").unwrap(),
            "http://localhost:8787"
        );
        assert!(normalize_broker_url("http://evil.example.com").is_err());
        assert!(normalize_broker_url("ftp://example.com").is_err());
        assert!(normalize_broker_url("https://").is_err());
    }

    #[test]
    fn test_build_broker_oauth_url() {
        let kc_default = test_kick_client();
        let def_res = kc_default
            .build_broker_oauth_authorize_url("", "127.0.0.1")
            .unwrap();
        assert_eq!(def_res["ok"], json!(true));
        assert_eq!(def_res["mode"], json!("broker"));
        assert!(
            def_res["url"]
                .as_str()
                .unwrap()
                .starts_with("https://comfy-companion-auth.comfygamerok.workers.dev/kick/login?")
        );

        let kc = test_kick_client();
        let res = kc
            .build_broker_oauth_authorize_url("https://comfy-auth.example.workers.dev/", "127.0.0.1")
            .unwrap();
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["mode"], json!("broker"));
        let url = res["url"].as_str().unwrap();
        assert!(url.starts_with("https://comfy-auth.example.workers.dev/kick/login?"));
        assert!(url.contains("host=127.0.0.1"));
        assert!(url.contains("code_challenge="));
        assert!(url.contains("state="));
        let guard = kc.pkce_states.lock().unwrap();
        assert_eq!(guard.len(), 1);
        let pending = guard.values().next().unwrap();
        assert_eq!(
            pending.broker_url.as_deref(),
            Some("https://comfy-auth.example.workers.dev")
        );
    }

    #[test]
    fn test_build_direct_oauth_url_127_workaround() {
        let kc = test_kick_client();
        let res = kc
            .build_oauth_authorize_url("my-client-id", "my-secret", "http://127.0.0.1:3800/auth/kick/callback")
            .unwrap();
        assert_eq!(res["mode"], json!("direct"));
        let url = res["url"].as_str().unwrap();
        assert!(url.contains("redirect=127.0.0.1&redirect_uri=http%3A%2F%2F127.0.0.1%3A3800%2Fauth%2Fkick%2Fcallback"));

        let res_lh = kc
            .build_oauth_authorize_url("my-client-id", "", "http://localhost:3800/auth/kick/callback")
            .unwrap();
        assert!(!res_lh["url"].as_str().unwrap().contains("redirect=127.0.0.1&"));
    }
}

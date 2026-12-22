use crate::chat_router::{ChatRouter, IncomingChatMsg, PlatformChatSender};
use crate::emotes::EmoteEngine;
use crate::state::{now_unix_ms, AppState};
use crate::twitch_eventsub::TwitchEventSubClient;
use crate::winhttp_client::WinHttpWebSocket;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SYNTH_COLORS: [&str; 8] = [
    "#ff2a85", "#b829ff", "#00f0ff", "#ffb800", "#f472b6", "#a855f7", "#38bdf8", "#fbbf24",
];

pub struct TwitchChatSender {
    irc: Arc<TwitchIRCClient>,
    eventsub: Arc<TwitchEventSubClient>,
}

impl TwitchChatSender {
    pub fn new(irc: Arc<TwitchIRCClient>, eventsub: Arc<TwitchEventSubClient>) -> Self {
        Self { irc, eventsub }
    }
}

impl PlatformChatSender for TwitchChatSender {
    fn send_message(&self, text: &str) -> Result<(), String> {
        match self.irc.send_chat_message(text) {
            Ok(()) => Ok(()),
            Err(irc_err) if irc_err.contains("reconectando") => {
                self.eventsub.send_helix_chat_message(text)?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn is_send_ready(&self) -> bool {
        if !self.irc.state.twitch_enabled() {
            return false;
        }
        let comp = self.irc.state.companion_snapshot();
        comp.get("twitchAuth")
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }
}

pub struct TwitchIRCClient {
    state: Arc<AppState>,
    emotes: Arc<EmoteEngine>,
    chat_router: Arc<ChatRouter>,
    active_ws: Mutex<Option<Arc<WinHttpWebSocket>>>,
    force_anonymous: AtomicBool,
    is_authenticated: AtomicBool,
    reconnect_now: AtomicBool,
}

impl TwitchIRCClient {
    pub fn new(
        state: Arc<AppState>,
        emotes: Arc<EmoteEngine>,
        chat_router: Arc<ChatRouter>,
    ) -> Self {
        Self {
            state,
            emotes,
            chat_router,
            active_ws: Mutex::new(None),
            force_anonymous: AtomicBool::new(false),
            is_authenticated: AtomicBool::new(false),
            reconnect_now: AtomicBool::new(false),
        }
    }

    pub fn spawn(self: &Arc<Self>) {
        let irc = Arc::clone(self);
        std::thread::Builder::new()
            .name("twitch-irc".to_string())
            .spawn(move || irc.run_loop())
            .ok();
    }

    pub fn reconnect(&self) {
        self.force_anonymous.store(false, Ordering::Relaxed);
        self.is_authenticated.store(false, Ordering::Relaxed);
        self.reconnect_now.store(true, Ordering::Relaxed);
        let old_ws = self.active_ws.lock().ok().and_then(|mut g| g.take());
        if let Some(ws) = old_ws {
            ws.close();
        }
    }

    pub fn send_chat_message(&self, text: &str) -> Result<(), String> {
        if !self.state.twitch_enabled() {
            return Err("Twitch está desactivado en Configuración.".to_string());
        }
        let comp = self.state.companion_snapshot();
        let has_token = comp
            .get("twitchAuth")
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_token {
            return Err("Conecta tu cuenta de Twitch primero para escribir en el chat.".to_string());
        }
        if !self.is_authenticated.load(Ordering::Acquire) {
            return Err("El chat IRC se está reconectando...".to_string());
        }

        let cleaned: String = text
            .replace(['\r', '\n'], " ")
            .trim()
            .chars()
            .take(500)
            .collect();
        if cleaned.is_empty() {
            return Err("El mensaje para el chat está vacío.".to_string());
        }

        let channel = comp
            .get("channel")
            .and_then(|v| v.as_str())
            .unwrap_or("comfygamers")
            .trim()
            .trim_start_matches('#')
            .to_ascii_lowercase();

        let ws = {
            let guard = self.active_ws.lock().map_err(|_| "IRC ocupado".to_string())?;
            guard.clone()
        }
        .ok_or_else(|| "El chat IRC se está reconectando...".to_string())?;

        ws.send_text(&format!("PRIVMSG #{channel} :{cleaned}"))?;

        let display = comp
            .get("twitchAuth")
            .and_then(|a| a.get("login"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&channel)
            .to_string();
        let badges = json!([{ "type": "broadcaster", "label": "STREAMER", "icon": "👑" }]);
        let _ = self
            .chat_router
            .inject_local_message("twitch", &display, &cleaned, "#ff2a85", badges, false);
        Ok(())
    }

    fn run_loop(&self) {
        while !self.state.is_shutdown() {
            if !self.state.twitch_enabled() {
                self.is_authenticated.store(false, Ordering::Release);
                self.state.update_runtime_status(|st| {
                    if st.irc_connected {
                        st.irc_connected = false;
                    }
                });
                for _ in 0..8 {
                    if self.state.is_shutdown() || self.reconnect_now.swap(false, Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                continue;
            }

            let comp = self.state.companion_snapshot();
            let channel = comp
                .get("channel")
                .and_then(|v| v.as_str())
                .unwrap_or("comfygamers")
                .trim()
                .trim_start_matches('#')
                .to_ascii_lowercase();
            let token = comp
                .get("twitchAuth")
                .and_then(|a| a.get("accessToken"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let login = comp
                .get("twitchAuth")
                .and_then(|a| a.get("login"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&channel)
                .to_ascii_lowercase();

            match WinHttpWebSocket::connect_with_recv_timeout("wss://irc-ws.chat.twitch.tv:443", 360_000) {
                Ok(ws) => {
                    if self.reconnect_now.swap(false, Ordering::Relaxed) || !self.state.twitch_enabled() {
                        ws.close();
                        continue;
                    }
                    let ws = Arc::new(ws);
                    if let Ok(mut g) = self.active_ws.lock() {
                        *g = Some(Arc::clone(&ws));
                    }

                    let use_anon = self.force_anonymous.swap(false, Ordering::Relaxed);
                    let authed = !token.is_empty() && !use_anon;
                    let mut hs_ok = ws
                        .send_text("CAP REQ :twitch.tv/tags twitch.tv/commands twitch.tv/membership")
                        .is_ok();
                    if hs_ok {
                        if authed {
                            let clean = token.trim_start_matches("oauth:").trim_start_matches("OAUTH:");
                            hs_ok = ws.send_text(&format!("PASS oauth:{clean}")).is_ok()
                                && ws.send_text(&format!("NICK {login}")).is_ok();
                        } else {
                            let rand_id = 10000 + (now_unix_ms() % 89999);
                            hs_ok = ws.send_text("PASS SCHMOOPIIE").is_ok()
                                && ws.send_text(&format!("NICK justinfan{rand_id}")).is_ok();
                        }
                    }
                    if hs_ok {
                        hs_ok = ws.send_text(&format!("JOIN #{channel}")).is_ok();
                    }

                    if hs_ok {
                        self.is_authenticated.store(authed, Ordering::Release);
                        self.state.update_runtime_status(|st| st.irc_connected = true);

                        while !self.state.is_shutdown() && self.state.twitch_enabled() {
                            match ws.recv_text() {
                                Ok(Some(raw)) => {
                                    for line in raw.split("\r\n") {
                                        if !line.is_empty() {
                                            self.handle_line(line, &ws);
                                        }
                                    }
                                }
                                Ok(None) | Err(_) => break,
                            }
                        }
                    }

                    self.is_authenticated.store(false, Ordering::Release);
                    if let Ok(mut g) = self.active_ws.lock() {
                        if let Some(cur) = g.as_ref() {
                            if Arc::ptr_eq(cur, &ws) {
                                *g = None;
                            }
                        }
                    }
                    self.state.update_runtime_status(|st| st.irc_connected = false);
                }
                Err(_) => {
                    self.is_authenticated.store(false, Ordering::Release);
                    self.state.update_runtime_status(|st| st.irc_connected = false);
                }
            }

            for _ in 0..20 {
                if self.state.is_shutdown() || self.reconnect_now.swap(false, Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if self.state.is_shutdown() {
                break;
            }
        }
    }

    fn handle_line(&self, line: &str, ws: &WinHttpWebSocket) {
        if line.starts_with("PING") {
            let pong = line.replacen("PING", "PONG", 1);
            let _ = ws.send_text(&pong);
            return;
        }

        let mut tags = HashMap::new();
        let mut rest = line;
        if rest.starts_with('@') {
            if let Some((tag_part, after)) = rest.split_once(' ') {
                tags = parse_irc_tags(tag_part);
                rest = after;
            }
        }

        if let Some((prefix_and_cmd, msg_text)) = split_privmsg(rest) {
            let login = prefix_and_cmd
                .trim_start_matches(':')
                .split('!')
                .next()
                .unwrap_or("usuario")
                .to_string();

            let mut text = msg_text.to_string();
            let mut is_action = false;
            if text.starts_with("\u{0001}ACTION ") && text.ends_with('\u{0001}') {
                text = text[8..text.len() - 1].to_string();
                is_action = true;
            }

            let display_name = tags
                .get("display-name")
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| login.clone());
            let color = pick_color(&display_name, tags.get("color").map(|s| s.as_str()));
            let badges = parse_badges(tags.get("badges").map(|s| s.as_str()).unwrap_or(""));
            let emotes_tag = tags.get("emotes").map(|s| s.as_str()).unwrap_or("");
            let tokens = self.emotes.tokenize(&text, emotes_tag, &self.state);
            let msg_id = tags
                .get("id")
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("msg-{}", now_unix_ms()));

            let chat_msg = IncomingChatMsg {
                id: msg_id,
                platform: "twitch".to_string(),
                username: login,
                display_name: display_name.clone(),
                color,
                badges,
                raw_text: text.clone(),
                tokens,
                is_action,
                is_first_message: tags.get("first-msg").map(|s| s == "1").unwrap_or(false),
                is_highlight: tags
                    .get("msg-id")
                    .map(|s| s == "highlighted-message")
                    .unwrap_or(false),
            };
            let _ = self.chat_router.handle_incoming(chat_msg);

            if !self.state.is_eventsub_connected() {
                if let Some(bits) = tags.get("bits").and_then(|b| b.parse::<u64>().ok()) {
                    if bits > 0 {
                        self.state.dispatch_alert(
                            json!({
                                "type": "cheer",
                                "platform": "twitch",
                                "user": display_name,
                                "bits": bits,
                                "amountDisplay": format!("{bits} Bits"),
                                "message": text
                            }),
                            true,
                        );
                    }
                }
            }
        } else if rest.contains(" USERNOTICE ") {
            if self.state.is_eventsub_connected() {
                return;
            }
            let msg_id = tags.get("msg-id").map(|s| s.as_str()).unwrap_or("");
            let display_name = tags
                .get("display-name")
                .or_else(|| tags.get("login"))
                .cloned()
                .unwrap_or_else(|| "Alguien".to_string());
            let user_text = rest
                .split_once("USERNOTICE ")
                .and_then(|(_, after)| after.split_once(" :"))
                .map(|(_, msg)| msg.to_string())
                .unwrap_or_default();

            match msg_id {
                "sub" | "resub" => {
                    let months = tags
                        .get("msg-param-cumulative-months")
                        .or_else(|| tags.get("msg-param-months"))
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(1);
                    let plan = tags
                        .get("msg-param-sub-plan")
                        .map(|s| s.as_str())
                        .unwrap_or("1000");
                    let tier = match plan {
                        "Prime" => "Prime",
                        "2000" => "Tier 2",
                        "3000" => "Tier 3",
                        _ => "Tier 1",
                    };
                    let msg = user_text.trim().to_string();
                    self.state.dispatch_alert(
                        json!({
                            "type": msg_id,
                            "platform": "twitch",
                            "user": display_name,
                            "months": months,
                            "tier": tier,
                            "message": msg
                        }),
                        true,
                    );
                }
                "subgift" => {
                    let recipient = tags
                        .get("msg-param-recipient-display-name")
                        .cloned()
                        .unwrap_or_else(|| "un espectador".to_string());
                    self.state.dispatch_alert(
                        json!({
                            "type": "giftsub",
                            "platform": "twitch",
                            "user": display_name,
                            "recipient": recipient,
                            "count": 1,
                            "message": ""
                        }),
                        true,
                    );
                }
                "submysterygift" => {
                    let count = tags
                        .get("msg-param-mass-gift-count")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(1);
                    self.state.dispatch_alert(
                        json!({
                            "type": "giftsub",
                            "platform": "twitch",
                            "user": display_name,
                            "count": count,
                            "message": ""
                        }),
                        true,
                    );
                }
                "raid" => {
                    let raider = tags
                        .get("msg-param-displayName")
                        .cloned()
                        .unwrap_or(display_name);
                    let viewers = tags
                        .get("msg-param-viewerCount")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(1);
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
                _ => {}
            }
        } else if rest.contains(" CLEARCHAT ") {
            let username = rest
                .split_once("CLEARCHAT ")
                .and_then(|(_, after)| after.split_once(" :"))
                .map(|(_, u)| u.trim().to_string());
            self.state
                .clear_recent_chat_scoped(Some("twitch"), username.as_deref());
            self.state.ws_hub.broadcast(
                "chat:clear",
                json!({ "platform": "twitch", "username": username }),
            );
        } else if rest.contains(" CLEARMSG ") {
            if let Some(target_id) = tags.get("target-msg-id") {
                self.state.delete_recent_chat_by_id(target_id);
                self.state
                    .ws_hub
                    .broadcast("chat:delete", json!({ "id": target_id }));
            }
        } else if rest.starts_with(":tmi.twitch.tv NOTICE ")
            && (rest.contains("Login authentication failed")
                || rest.contains("Improperly formatted auth"))
        {
            self.force_anonymous.store(true, Ordering::Relaxed);
            self.is_authenticated.store(false, Ordering::Release);
            ws.close();
        }
    }

    pub fn inject_chat_message(
        &self,
        display_name: &str,
        text: &str,
        color: &str,
        badges: Value,
    ) -> Value {
        self.chat_router
            .inject_local_message("twitch", display_name, text, color, badges, true)
    }
}

fn split_privmsg(rest: &str) -> Option<(&str, &str)> {
    let idx = rest.find(" PRIVMSG #")?;
    let after_cmd = &rest[idx + 10..];
    let (_, msg) = after_cmd.split_once(" :")?;
    Some((&rest[..idx], msg))
}

pub fn parse_irc_tags(tag_str: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let trimmed = tag_str.strip_prefix('@').unwrap_or(tag_str);
    for pair in trimmed.split(';') {
        if let Some((k, v)) = pair.split_once('=') {
            let mut out = String::with_capacity(v.len());
            let mut chars = v.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    match chars.next() {
                        Some('s') => out.push(' '),
                        Some(':') => out.push(';'),
                        Some('\\') => out.push('\\'),
                        Some('r') => out.push('\r'),
                        Some('n') => out.push('\n'),
                        Some(other) => out.push(other),
                        None => {}
                    }
                } else {
                    out.push(c);
                }
            }
            map.insert(k.to_string(), out);
        } else if !pair.is_empty() {
            map.insert(pair.to_string(), String::new());
        }
    }
    map
}

fn parse_badges(badges_str: &str) -> Value {
    let mut list = Vec::new();
    for p in badges_str.split(',') {
        let kind = p.split('/').next().unwrap_or("");
        match kind {
            "broadcaster" => list.push(json!({ "type": "broadcaster", "label": "STREAMER", "icon": "👑" })),
            "moderator" => list.push(json!({ "type": "moderator", "label": "MOD", "icon": "⚔️" })),
            "vip" => list.push(json!({ "type": "vip", "label": "VIP", "icon": "💎" })),
            "subscriber" | "founder" => list.push(json!({ "type": "subscriber", "label": "SUB", "icon": "⭐" })),
            "prime" | "premium" => list.push(json!({ "type": "prime", "label": "PRIME", "icon": "👑" })),
            _ => {}
        }
    }
    Value::Array(list)
}

fn pick_color(username: &str, tag_color: Option<&str>) -> String {
    if let Some(c) = tag_color {
        if c.starts_with('#') && c.len() >= 4 {
            return c.to_string();
        }
    }
    let mut hash: i32 = 0;
    for b in username.bytes() {
        hash = (b as i32).wrapping_add(hash.wrapping_shl(5).wrapping_sub(hash));
    }
    SYNTH_COLORS[hash.unsigned_abs() as usize % SYNTH_COLORS.len()].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_irc_tags() {
        let tags = parse_irc_tags("@badge-info=;badges=broadcaster/1,subscriber/12;color=#FF2A85;display-name=Comfy\\sGamers;first-msg=1");
        assert_eq!(tags.get("display-name").unwrap(), "Comfy Gamers");
        assert_eq!(tags.get("color").unwrap(), "#FF2A85");
        assert_eq!(tags.get("first-msg").unwrap(), "1");
    }
}

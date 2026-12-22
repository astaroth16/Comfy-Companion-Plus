use crate::community::CommunityEngine;
use crate::emotes::EmoteEngine;
use crate::state::{normalize_platform, now_unix_ms, AppState};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};

pub trait PlatformChatSender: Send + Sync {
    fn send_message(&self, text: &str) -> Result<(), String>;
    fn is_send_ready(&self) -> bool;
}

#[derive(Debug, Clone)]
pub struct IncomingChatMsg {
    pub id: String,
    pub platform: String,
    pub username: String,
    pub display_name: String,
    pub color: String,
    pub badges: Value,
    pub raw_text: String,
    pub tokens: Vec<Value>,
    pub is_action: bool,
    pub is_first_message: bool,
    pub is_highlight: bool,
}

pub struct ChatRouter {
    state: Arc<AppState>,
    emotes: Arc<EmoteEngine>,
    community: Arc<CommunityEngine>,
    cooldown_state: Mutex<(u64, HashMap<String, u64>)>,
    senders: RwLock<HashMap<String, Arc<dyn PlatformChatSender>>>,
}

impl ChatRouter {
    pub fn new(
        state: Arc<AppState>,
        emotes: Arc<EmoteEngine>,
        community: Arc<CommunityEngine>,
    ) -> Self {
        Self {
            state,
            emotes,
            community,
            cooldown_state: Mutex::new((0, HashMap::new())),
            senders: RwLock::new(HashMap::new()),
        }
    }

    pub fn register_sender(&self, platform: &str, sender: Arc<dyn PlatformChatSender>) {
        let key = normalize_platform(platform).to_string();
        if let Ok(mut g) = self.senders.write() {
            g.insert(key, sender);
        }
    }

    fn get_sender(&self, platform: &str) -> Option<Arc<dyn PlatformChatSender>> {
        let key = normalize_platform(platform);
        self.senders.read().ok()?.get(key).cloned()
    }

    fn should_ignore_user(&self, username: &str, display_name: &str) -> bool {
        let comp = self.state.companion_snapshot();
        let Some(cfg) = comp.get("chatConfig") else {
            return false;
        };
        if !cfg.get("ignoreBots").and_then(|v| v.as_bool()).unwrap_or(false) {
            return false;
        }
        let u_low = username.trim().to_ascii_lowercase();
        let d_low = display_name.trim().to_ascii_lowercase();
        let ignored = cfg
            .get("ignoredUsers")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter().any(|x| {
                    let item = x.as_str().unwrap_or("").trim().to_ascii_lowercase();
                    !item.is_empty() && (item == u_low || item == d_low)
                })
            })
            .unwrap_or(false);
        ignored
    }

    pub fn handle_incoming(&self, msg: IncomingChatMsg) -> Option<Value> {
        let platform = normalize_platform(&msg.platform).to_string();
        if self.should_ignore_user(&msg.username, &msg.display_name) {
            return None;
        }

        let chat_msg = json!({
            "id": msg.id,
            "platform": platform,
            "username": msg.username,
            "displayName": msg.display_name,
            "color": msg.color,
            "badges": msg.badges,
            "rawText": msg.raw_text,
            "tokens": msg.tokens,
            "isAction": msg.is_action,
            "isFirstMessage": msg.is_first_message,
            "isHighlight": msg.is_highlight
        });

        self.state.push_chat_message(chat_msg.clone());
        self.state.ws_hub.broadcast("chat:message", chat_msg.clone());
        self.check_soundboard_command(&msg.raw_text, &msg.display_name, &msg.badges);

        if let Some(reply) = self.community.on_chat_message(
            &platform,
            &msg.username,
            &msg.display_name,
            &msg.raw_text,
            &msg.tokens,
            &msg.badges,
        ) {
            self.spawn_reply_send(platform, reply);
        }

        Some(chat_msg)
    }

    fn spawn_reply_send(&self, platform: String, reply: String) {
        if let Some(sender) = self.get_sender(&platform) {
            if sender.is_send_ready() {
                let _ = std::thread::Builder::new()
                    .name(format!("chat-reply-{platform}"))
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let _ = sender.send_message(&reply);
                    });
            }
        }
    }

    pub fn inject_local_message(
        &self,
        platform: &str,
        display_name: &str,
        text: &str,
        color: &str,
        badges: Value,
        run_triggers: bool,
    ) -> Value {
        let plat = normalize_platform(platform).to_string();
        let tokens = if plat == "kick" {
            self.emotes.tokenize_kick(text, &self.state)
        } else {
            self.emotes.tokenize(text, "", &self.state)
        };
        let badges_arr = if badges.is_array() {
            badges
        } else {
            json!([
                { "type": "broadcaster", "label": "STREAMER", "icon": "👑" },
                { "type": "vip", "label": "VIP", "icon": "💎" }
            ])
        };

        let msg_id = format!("sim-{plat}-{}", now_unix_ms());
        let login = display_name.to_ascii_lowercase();
        let chat_msg = json!({
            "id": msg_id,
            "platform": plat,
            "username": login,
            "displayName": display_name,
            "color": color,
            "badges": badges_arr,
            "rawText": text,
            "tokens": tokens,
            "isAction": false,
            "isFirstMessage": false,
            "isHighlight": false
        });

        self.state.push_chat_message(chat_msg.clone());
        self.state.ws_hub.broadcast("chat:message", chat_msg.clone());

        if run_triggers {
            self.check_soundboard_command(text, display_name, &badges_arr);
            if let Some(reply) = self.community.on_chat_message(
                &plat,
                &login,
                display_name,
                text,
                &tokens,
                &badges_arr,
            ) {
                self.spawn_reply_send(plat, reply);
            }
        }

        chat_msg
    }

    pub fn send_to_platform(&self, platform: &str, text: &str) -> Result<(), String> {
        let plat = normalize_platform(platform);
        let sender = self
            .get_sender(plat)
            .ok_or_else(|| format!("La plataforma '{plat}' no está registrada."))?;
        sender.send_message(text)
    }

    pub fn send_to_targets(&self, targets: &[String], text: &str) -> Value {
        let resolved: Vec<&str> = if targets.is_empty()
            || targets
                .iter()
                .any(|t| t.trim().eq_ignore_ascii_case("all"))
        {
            vec!["twitch", "kick", "youtube"]
        } else {
            let mut out = Vec::new();
            for t in targets {
                let norm = normalize_platform(t);
                if !out.contains(&norm) {
                    out.push(norm);
                }
            }
            out
        };

        let mut results = serde_json::Map::new();
        let mut any_ok = false;
        let send_all_mode = targets.is_empty()
            || targets
                .iter()
                .any(|t| t.trim().eq_ignore_ascii_case("all"));

        for plat in resolved {
            if let Some(sender) = self.get_sender(plat) {
                if send_all_mode && !sender.is_send_ready() {
                    results.insert(
                        plat.to_string(),
                        json!({ "ok": false, "skipped": true, "error": "Plataforma no conectada para enviar" }),
                    );
                    continue;
                }
                match sender.send_message(text) {
                    Ok(()) => {
                        any_ok = true;
                        results.insert(plat.to_string(), json!({ "ok": true }));
                    }
                    Err(err) => {
                        results.insert(plat.to_string(), json!({ "ok": false, "error": err }));
                    }
                }
            } else {
                results.insert(
                    plat.to_string(),
                    json!({ "ok": false, "error": "Plataforma no disponible" }),
                );
            }
        }

        json!({
            "ok": any_ok,
            "results": Value::Object(results)
        })
    }

    pub fn broadcast_bot_reply(&self, preferred_platform: Option<&str>, text: &str) {
        if let Some(plat) = preferred_platform {
            let plat_norm = normalize_platform(plat).to_string();
            self.spawn_reply_send(plat_norm, text.to_string());
            return;
        }
        let snapshot: Vec<(String, Arc<dyn PlatformChatSender>)> = self
            .senders
            .read()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), Arc::clone(v))).collect())
            .unwrap_or_default();
        for (plat, sender) in snapshot {
            if sender.is_send_ready() {
                let msg = text.to_string();
                let _ = std::thread::Builder::new()
                    .name(format!("bot-reply-{plat}"))
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let _ = sender.send_message(&msg);
                    });
            }
        }
    }

    pub fn check_soundboard_command(&self, text: &str, display_name: &str, badges: &Value) {
        let first_word = text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if first_word.is_empty() {
            return;
        }

        let sb = self.state.soundboard_snapshot();
        if !sb.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) {
            return;
        }
        if !sb
            .get("chatTriggersEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
        {
            return;
        }

        let Some(items) = sb.get("items").and_then(|v| v.as_array()) else {
            return;
        };
        let matched = items.iter().find(|it| {
            let Some(cmd) = it.get("command").and_then(|v| v.as_str()) else {
                return false;
            };
            let cmd_low = cmd.trim().to_ascii_lowercase();
            !cmd_low.is_empty() && (cmd_low == first_word || format!("!{cmd_low}") == first_word)
        });
        let Some(item) = matched else {
            return;
        };

        let perm = item
            .get("permission")
            .and_then(|v| v.as_str())
            .unwrap_or("everyone");
        let (allowed, is_broadcaster) = check_badge_permission(badges, perm);
        if !allowed {
            return;
        }

        let now = now_unix_ms();
        let item_id = item
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let global_cd = sb
            .get("globalCooldownSec")
            .and_then(|v| v.as_u64())
            .unwrap_or(3)
            * 1000;
        let item_cd = item
            .get("cooldownSec")
            .and_then(|v| v.as_u64())
            .unwrap_or(8)
            * 1000;

        {
            let Ok(mut state_guard) = self.cooldown_state.lock() else {
                return;
            };
            if !is_broadcaster {
                if now.saturating_sub(state_guard.0) < global_cd {
                    return;
                }
                if let Some(&last_it) = state_guard.1.get(&item_id) {
                    if now.saturating_sub(last_it) < item_cd {
                        return;
                    }
                }
            }
            if state_guard.1.len() > 128 {
                state_guard
                    .1
                    .retain(|_, ts| now.saturating_sub(*ts) < 120_000);
            }
            state_guard.0 = now;
            state_guard.1.insert(item_id, now);
        }

        self.state.dispatch_soundboard(item, display_name, "chat");
    }
}

pub fn check_badge_permission(badges: &Value, perm: &str) -> (bool, bool) {
    let mut badge_types = HashSet::new();
    if let Some(arr) = badges.as_array() {
        for b in arr {
            if let Some(t) = b
                .get("type")
                .or_else(|| b.get("id"))
                .and_then(|v| v.as_str())
            {
                badge_types.insert(t.to_ascii_lowercase());
            }
        }
    }

    let is_broadcaster = badge_types.contains("broadcaster") || badge_types.contains("owner");
    let is_mod = is_broadcaster || badge_types.contains("moderator") || badge_types.contains("staff");
    let is_vip = is_mod
        || badge_types.contains("vip")
        || badge_types.contains("verified")
        || badge_types.contains("sub_gifter");
    let is_sub = is_vip
        || badge_types.contains("subscriber")
        || badge_types.contains("founder")
        || badge_types.contains("prime")
        || badge_types.contains("member")
        || badge_types.contains("sponsor")
        || badge_types.contains("og");

    let allowed = match perm.trim().to_ascii_lowercase().as_str() {
        "broadcaster" => is_broadcaster,
        "mods" | "mod" => is_mod,
        "vip" => is_vip,
        "subs" | "sub" => is_sub,
        _ => true,
    };
    (allowed, is_broadcaster)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_hub::WsHub;
    use std::path::PathBuf;

    fn test_router() -> ChatRouter {
        let dir = std::env::temp_dir().join(format!("comfy_router_test_{}", now_unix_ms()));
        let ws = Arc::new(WsHub::new());
        let state = Arc::new(AppState::load(dir, PathBuf::new(), Vec::new(), ws));
        let emotes = Arc::new(EmoteEngine::new());
        let community = Arc::new(CommunityEngine::new(Arc::clone(&state)));
        ChatRouter::new(state, emotes, community)
    }

    #[test]
    fn test_badge_permissions_multiplatform() {
        let yt_owner = json!([{ "type": "owner" }]);
        assert_eq!(check_badge_permission(&yt_owner, "broadcaster"), (true, true));
        assert_eq!(check_badge_permission(&yt_owner, "mods"), (true, true));

        let yt_member = json!([{ "type": "member" }]);
        assert_eq!(check_badge_permission(&yt_member, "subs"), (true, false));
        assert_eq!(check_badge_permission(&yt_member, "vip"), (false, false));

        let kick_og = json!([{ "type": "og" }]);
        assert_eq!(check_badge_permission(&kick_og, "subs"), (true, false));
        assert_eq!(check_badge_permission(&kick_og, "mods"), (false, false));

        let kick_verified = json!([{ "type": "verified" }]);
        assert_eq!(check_badge_permission(&kick_verified, "vip"), (true, false));
        assert_eq!(check_badge_permission(&kick_verified, "mods"), (false, false));
    }

    #[test]
    fn test_ignored_bot_filtering() {
        let router = test_router();
        router.state.update_companion(&json!({
            "chatConfig": { "ignoreBots": true }
        }));
        let bot_msg = IncomingChatMsg {
            id: "b1".to_string(),
            platform: "kick".to_string(),
            username: "botrix".to_string(),
            display_name: "BotRix".to_string(),
            color: "#53fc18".to_string(),
            badges: json!([]),
            raw_text: "hello".to_string(),
            tokens: vec![],
            is_action: false,
            is_first_message: false,
            is_highlight: false,
        };
        assert!(router.handle_incoming(bot_msg).is_none());

        let user_msg = IncomingChatMsg {
            id: "u1".to_string(),
            platform: "youtube".to_string(),
            username: "viewer1".to_string(),
            display_name: "Viewer1".to_string(),
            color: "#ff0033".to_string(),
            badges: json!([]),
            raw_text: "hola!".to_string(),
            tokens: vec![],
            is_action: false,
            is_first_message: false,
            is_highlight: false,
        };
        let emitted = router.handle_incoming(user_msg).unwrap();
        assert_eq!(emitted["platform"], json!("youtube"));
        assert_eq!(router.state.recent_chat_snapshot().len(), 1);
    }
}

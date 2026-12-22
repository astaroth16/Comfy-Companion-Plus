use crate::state::{now_unix_ms, AppState};
use serde_json::{json, Map, Value};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_ACTIVE_CHATTERS: usize = 1000;
const MAX_WORD_COUNTS: usize = 1000;
const MAX_EMOTE_COUNTS: usize = 500;
const MAX_WHEEL_HISTORY: usize = 25;
const MAX_WINNERS_HISTORY: usize = 25;

const DEFAULT_STOP_WORDS: &[&str] = &[
    // Spanish
    "que", "los", "las", "del", "una", "uno", "unos", "unas", "con", "por", "para", "como",
    "pero", "mas", "más", "este", "esta", "esto", "estos", "estas", "ese", "esa", "eso", "esos",
    "esas", "aqui", "aquí", "alla", "allá", "muy", "sin", "sobre", "entre", "desde", "hasta",
    "cuando", "donde", "dónde", "quien", "quién", "cual", "cuál", "todo", "toda", "todos", "todas",
    "nada", "algo", "solo", "sólo", "bien", "mal", "soy", "eres", "son", "fue", "era", "hay",
    "tiene", "tengo", "tienes", "voy", "vas", "van", "estoy", "estas", "estás", "esta", "está",
    "estan", "están", "nos", "les", "mis", "tus", "sus", "ese", "fue", "ser", "ver", "dar",
    "hola", "pues", "porque", "tambien", "también", "ahora", "antes", "despues", "después",
    "siempre", "nunca", "cada", "otro", "otra", "otros", "otras", "mucho", "poco", "tan", "ya",
    "no", "si", "sí", "el", "la", "un", "de", "en", "es", "se", "me", "te", "lo", "le", "al",
    "mi", "tu", "su", "yo", "ni", "ha", "he",
    // English
    "the", "and", "for", "are", "but", "not", "you", "all", "can", "had", "her", "was", "one",
    "our", "out", "day", "get", "has", "him", "his", "how", "man", "new", "now", "old", "see",
    "two", "way", "who", "did", "its", "let", "put", "say", "she", "too", "use", "this", "that",
    "with", "have", "from", "they", "will", "would", "there", "their", "what", "about", "which",
    "when", "make", "like", "time", "just", "know", "take", "into", "your", "good", "some", "them",
];

pub fn default_community_config() -> Value {
    json!({
        "currency": {
            "enabled": true,
            "name": "ComfyCoins",
            "earnPerMessage": 10,
            "earnCooldownSec": 30,
            "subMultiplier": 2.0,
            "vipMultiplier": 1.5,
            "pointsCommand": "!puntos",
            "topCommand": "!top",
            "balances": {}
        },
        "wheel": {
            "enabled": true,
            "title": "Ruleta de la Comunidad",
            "theme": "neon",
            "accentColor": "#ff2a85",
            "spinDurationMs": 5500,
            "soundEnabled": true,
            "transparentMode": false,
            "avoidRepeat": true,
            "announceInChat": true,
            "chatCommand": "!ruleta",
            "chatCommandEnabled": true,
            "chatCost": 50,
            "chatPermission": "everyone",
            "chatCooldownSec": 15,
            "rewardTriggerEnabled": true,
            "rewardTitleMatch": "Girar Ruleta",
            "segments": [
                { "id": "seg-1", "label": "Saludo VIP", "color": "#ff2a85", "weight": 1, "message": "¡Te ganaste un saludo VIP especial en vivo!" },
                { "id": "seg-2", "label": "Beber Agua", "color": "#00f0ff", "weight": 1, "message": "¡Hora de hidratarse! Un buen sorbo de agua." },
                { "id": "seg-3", "label": "Doble Suerte", "color": "#a855f7", "weight": 1, "message": "¡Giro de buena suerte! +2x energía en el chat." },
                { "id": "seg-4", "label": "Modo Pro", "color": "#22c55e", "weight": 1, "message": "¡Se activa el modo concentración máxima!" },
                { "id": "seg-5", "label": "F en el chat", "color": "#f97316", "weight": 1, "message": "¡Todos a spamear F para presentar respetos!" },
                { "id": "seg-6", "label": "Elegir Canción", "color": "#eab308", "weight": 1, "message": "¡Premio mayor! Puedes pedir la próxima canción." }
            ],
            "history": []
        },
        "giveaway": {
            "title": "Sorteo de la Comunidad",
            "keyword": "!participar",
            "isOpen": false,
            "theme": "neon",
            "accentColor": "#00f0ff",
            "subMultiplier": 2.0,
            "vipMultiplier": 1.5,
            "announceInChat": true,
            "excludedBots": [
                "nightbot",
                "streamelements",
                "moobot",
                "fossabot",
                "soundalerts",
                "wizebot",
                "streamlabs",
                "kickbot",
                "botrix"
            ],
            "winnersHistory": []
        },
        "chatStats": {
            "theme": "neon",
            "layout": "horizontal",
            "accentColor": "#a855f7",
            "bgOpacity": 88,
            "showTopEmotes": true,
            "showTopWords": true,
            "showKeywords": true,
            "showBestCombo": true,
            "maxItems": 5,
            "minWordLen": 3,
            "ignoredWords": [],
            "keywordCounters": [
                { "id": "kw-f", "label": "F en el chat", "words": ["f", "rip"], "emoji": "💀", "color": "#ef4444", "count": 0 },
                { "id": "kw-gg", "label": "GGs", "words": ["gg", "ggs"], "emoji": "🏆", "color": "#22c55e", "count": 0 }
            ]
        }
    })
}

#[derive(Clone, Debug)]
struct ActiveChatter {
    username: String,
    display_name: String,
    platform: String,
    is_sub: bool,
    is_vip: bool,
    is_mod: bool,
    last_seen_ms: u64,
}

#[derive(Clone, Debug)]
struct EmoteStat {
    name: String,
    url: String,
    provider: String,
    count: u64,
}

#[derive(Clone, Debug)]
struct BestCombo {
    emote_name: String,
    emote_url: String,
    count: u64,
}

#[derive(Clone, Debug)]
struct GiveawayEntry {
    username: String,
    display_name: String,
    platform: String,
    is_sub: bool,
    is_vip: bool,
    weight: f64,
}

struct CommunityRuntime {
    active_chatters: HashMap<String, ActiveChatter>,
    emote_counts: HashMap<String, EmoteStat>,
    word_counts: HashMap<String, u64>,
    best_combo: BestCombo,
    total_messages: u64,
    giveaway_entries: Vec<GiveawayEntry>,
    last_earn_ms: HashMap<String, u64>,
    wheel_cooldowns_ms: HashMap<String, u64>,
    pending_balances: HashMap<String, u64>,
    balances_dirty: bool,
    last_stats_broadcast: Instant,
    last_balance_flush: Instant,
}

impl CommunityRuntime {
    fn new() -> Self {
        Self {
            active_chatters: HashMap::new(),
            emote_counts: HashMap::new(),
            word_counts: HashMap::new(),
            best_combo: BestCombo {
                emote_name: String::new(),
                emote_url: String::new(),
                count: 0,
            },
            total_messages: 0,
            giveaway_entries: Vec::new(),
            last_earn_ms: HashMap::new(),
            wheel_cooldowns_ms: HashMap::new(),
            pending_balances: HashMap::new(),
            balances_dirty: false,
            last_stats_broadcast: Instant::now() - Duration::from_secs(10),
            last_balance_flush: Instant::now(),
        }
    }
}

pub struct CommunityEngine {
    state: Arc<AppState>,
    runtime: Mutex<CommunityRuntime>,
    rng_counter: AtomicU64,
}

impl CommunityEngine {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            runtime: Mutex::new(CommunityRuntime::new()),
            rng_counter: AtomicU64::new(1),
        }
    }

    fn next_rand_unit(&self) -> f64 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(now_unix_ms());
        hasher.write_u64(self.rng_counter.fetch_add(1, Ordering::Relaxed));
        let mut x = hasher.finish();
        // SplitMix64 finalizer
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^= x >> 31;
        ((x >> 11) as f64) / ((1u64 << 53) as f64)
    }

    fn pick_weighted_wheel_index(
        &self,
        segments: &[Value],
        avoid_repeat: bool,
        last_id: Option<&str>,
        last_label: Option<&str>,
    ) -> usize {
        if segments.len() <= 1 {
            return 0;
        }
        let mut eligible: Vec<usize> = if avoid_repeat {
            segments
                .iter()
                .enumerate()
                .filter(|(_, seg)| {
                    if let Some(lid) = last_id.filter(|s| !s.is_empty()) {
                        seg.get("id").and_then(|v| v.as_str()).unwrap_or("") != lid
                    } else if let Some(ll) = last_label.filter(|s| !s.is_empty()) {
                        seg.get("label").and_then(|v| v.as_str()).unwrap_or("") != ll
                    } else {
                        true
                    }
                })
                .map(|(i, _)| i)
                .collect()
        } else {
            (0..segments.len()).collect()
        };
        if eligible.is_empty() {
            eligible = (0..segments.len()).collect();
        }

        let mut total_weight = 0.0f64;
        for &idx in &eligible {
            let w = segments[idx]
                .get("weight")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0);
            total_weight += w.max(0.1);
        }
        let mut roll = self.next_rand_unit() * total_weight;
        let mut chosen_idx = eligible[0];
        for &idx in &eligible {
            let w = segments[idx]
                .get("weight")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0)
                .max(0.1);
            if roll < w {
                chosen_idx = idx;
                break;
            }
            roll -= w;
            chosen_idx = idx;
        }
        chosen_idx
    }

    fn community_config(&self) -> Value {
        let comp = self.state.companion_snapshot();
        comp.get("community")
            .cloned()
            .unwrap_or_else(default_community_config)
    }

    fn build_stats_payload(&self, cfg: &Value, rt: &CommunityRuntime) -> Value {
        let cs = cfg.get("chatStats").cloned().unwrap_or_else(|| json!({}));
        let max_items = cs
            .get("maxItems")
            .and_then(|v| v.as_u64())
            .unwrap_or(5)
            .clamp(1, 20) as usize;

        let mut emotes_vec: Vec<&EmoteStat> = rt.emote_counts.values().collect();
        emotes_vec.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        let top_emotes: Vec<Value> = emotes_vec
            .into_iter()
            .take(max_items)
            .map(|e| {
                json!({
                    "name": e.name,
                    "url": e.url,
                    "provider": e.provider,
                    "count": e.count
                })
            })
            .collect();

        let mut words_vec: Vec<(&String, &u64)> = rt.word_counts.iter().collect();
        words_vec.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let top_words: Vec<Value> = words_vec
            .into_iter()
            .take(max_items)
            .map(|(w, c)| json!({ "word": w, "count": c }))
            .collect();

        let kw = cs
            .get("keywordCounters")
            .cloned()
            .unwrap_or_else(|| json!([]));

        json!({
            "config": cs,
            "totalMessages": rt.total_messages,
            "activeChattersCount": rt.active_chatters.len(),
            "topEmotes": top_emotes,
            "topWords": top_words,
            "keywordCounters": kw,
            "bestCombo": {
                "emoteName": rt.best_combo.emote_name,
                "emoteUrl": rt.best_combo.emote_url,
                "count": rt.best_combo.count
            }
        })
    }

    fn build_giveaway_entries_json(rt: &CommunityRuntime) -> Vec<Value> {
        rt.giveaway_entries
            .iter()
            .map(|e| {
                json!({
                    "username": e.username,
                    "displayName": e.display_name,
                    "platform": e.platform,
                    "isSub": e.is_sub,
                    "isVip": e.is_vip,
                    "weight": e.weight
                })
            })
            .collect()
    }

    fn merged_balances(&self, cfg: &Value, rt: &CommunityRuntime) -> Map<String, Value> {
        let mut map = cfg
            .get("currency")
            .and_then(|c| c.get("balances"))
            .and_then(|b| b.as_object())
            .cloned()
            .unwrap_or_default();
        for (k, v) in &rt.pending_balances {
            map.insert(k.clone(), json!(v));
        }
        map
    }

    fn flush_pending_balances_locked(&self, cfg: &Value, rt: &mut CommunityRuntime, force: bool) {
        if !rt.balances_dirty {
            return;
        }
        if !force && rt.last_balance_flush.elapsed() < Duration::from_secs(30) {
            return;
        }
        let merged = self.merged_balances(cfg, rt);
        rt.balances_dirty = false;
        rt.last_balance_flush = Instant::now();
        rt.pending_balances.clear();
        self.state.update_companion(&json!({
            "community": {
                "currency": {
                    "balances": Value::Object(merged)
                }
            }
        }));
    }

    pub fn snapshot(&self) -> Value {
        let cfg = self.community_config();
        let Ok(rt) = self.runtime.lock() else {
            return json!({ "config": cfg });
        };
        let stats = self.build_stats_payload(&cfg, &rt);
        let entries = Self::build_giveaway_entries_json(&rt);
        let mut chatters: Vec<&ActiveChatter> = rt.active_chatters.values().collect();
        chatters.sort_by(|a, b| b.last_seen_ms.cmp(&a.last_seen_ms));
        let active_chatters: Vec<Value> = chatters
            .into_iter()
            .take(150)
            .map(|c| {
                json!({
                    "username": c.username,
                    "displayName": c.display_name,
                    "platform": c.platform,
                    "isSub": c.is_sub,
                    "isVip": c.is_vip,
                    "isMod": c.is_mod,
                    "lastSeenMs": c.last_seen_ms
                })
            })
            .collect();

        let balances = self.merged_balances(&cfg, &rt);
        let mut lb_vec: Vec<(String, u64)> = balances
            .iter()
            .filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n)))
            .collect();
        lb_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let leaderboard: Vec<Value> = lb_vec
            .into_iter()
            .take(25)
            .map(|(u, p)| json!({ "username": u, "points": p }))
            .collect();

        json!({
            "config": cfg,
            "stats": stats,
            "giveawayEntries": entries,
            "activeChatters": active_chatters,
            "leaderboard": leaderboard
        })
    }

    pub fn update_config(&self, section: &str, patch: Value) -> Result<Value, String> {
        if !matches!(section, "wheel" | "giveaway" | "chatStats" | "currency") {
            return Err("Sección de comunidad inválida.".to_string());
        }
        let mut wrapper = Map::new();
        wrapper.insert(section.to_string(), patch);
        self.state
            .update_companion(&json!({ "community": Value::Object(wrapper) }));

        let snap = self.snapshot();
        self.state.ws_hub.broadcast("community:update", snap.clone());
        if section == "chatStats" {
            if let Some(st) = snap.get("stats") {
                self.state.ws_hub.broadcast("community:stats", st.clone());
            }
        }
        Ok(snap)
    }

    pub fn spin_wheel(&self, triggered_by: &str, source: &str) -> Result<(Value, Option<String>), String> {
        let cfg = self.community_config();
        let wheel = cfg.get("wheel").cloned().unwrap_or_else(|| json!({}));
        let segments = wheel
            .get("segments")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if segments.is_empty() {
            return Err("La ruleta no tiene opciones configuradas.".to_string());
        }

        let avoid_repeat = wheel
            .get("avoidRepeat")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let mut history = wheel
            .get("history")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let last_seg_id = history
            .first()
            .and_then(|h| h.get("segmentId"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let last_label = history
            .first()
            .and_then(|h| h.get("label"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let chosen_idx = self.pick_weighted_wheel_index(
            &segments,
            avoid_repeat,
            last_seg_id.as_deref(),
            last_label.as_deref(),
        );
        let chosen_seg = segments[chosen_idx].clone();
        let seg_id = chosen_seg
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let label = chosen_seg
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or("Premio")
            .to_string();
        let win_msg = chosen_seg
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let spin_id = format!("spin-{}-{}", now_unix_ms(), self.rng_counter.fetch_add(1, Ordering::Relaxed));
        let history_entry = json!({
            "id": spin_id,
            "segmentId": seg_id,
            "triggeredBy": triggered_by,
            "source": source,
            "label": label,
            "message": win_msg,
            "ts": now_unix_ms()
        });

        history.insert(0, history_entry);
        history.truncate(MAX_WHEEL_HISTORY);

        self.state.update_companion(&json!({
            "community": {
                "wheel": {
                    "history": history
                }
            }
        }));

        let payload = json!({
            "spinId": spin_id,
            "triggeredBy": triggered_by,
            "source": source,
            "segmentIndex": chosen_idx,
            "segment": chosen_seg,
            "wheelConfig": wheel,
            "ts": now_unix_ms()
        });
        self.state.ws_hub.broadcast("wheel:spin", payload.clone());
        self.state.ws_hub.broadcast("community:update", self.snapshot());

        let announce = wheel
            .get("announceInChat")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let chat_reply = if announce {
            if win_msg.is_empty() {
                Some(format!("🎡 @{triggered_by} giró la ruleta y sacó: {label}!"))
            } else {
                Some(format!("🎡 @{triggered_by} giró la ruleta y sacó: {label}! — {win_msg}"))
            }
        } else {
            None
        };

        Ok((payload, chat_reply))
    }

    pub fn on_channel_point_redemption(&self, user: &str, reward_title: &str) -> Option<String> {
        let cfg = self.community_config();
        let wheel = cfg.get("wheel")?;
        if !wheel.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) {
            return None;
        }
        if !wheel
            .get("rewardTriggerEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
        {
            return None;
        }
        let target = wheel
            .get("rewardTitleMatch")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if target.is_empty() {
            return None;
        }
        let actual = reward_title.trim().to_ascii_lowercase();
        if actual == target || actual.contains(&target) {
            if let Ok((_, reply)) = self.spin_wheel(user, "channel_points") {
                return reply;
            }
        }
        None
    }

    pub fn on_emote_combo(&self, emote_name: &str, emote_url: &str, count: usize) {
        let count_u64 = count as u64;
        let cfg = self.community_config();
        let stats_payload = {
            let Ok(mut rt) = self.runtime.lock() else {
                return;
            };
            if count_u64 <= rt.best_combo.count {
                return;
            }
            rt.best_combo = BestCombo {
                emote_name: emote_name.to_string(),
                emote_url: emote_url.to_string(),
                count: count_u64,
            };
            self.build_stats_payload(&cfg, &rt)
        };
        self.state.ws_hub.broadcast("community:stats", stats_payload);
    }

    pub fn on_chat_message(
        &self,
        platform: &str,
        login: &str,
        display_name: &str,
        text: &str,
        tokens: &[Value],
        badges: &Value,
    ) -> Option<String> {
        let plat_norm = crate::state::normalize_platform(platform).to_string();
        let user_key = if login.trim().is_empty() {
            display_name.trim().to_ascii_lowercase()
        } else {
            login.trim().to_ascii_lowercase()
        };
        if user_key.is_empty() {
            return None;
        }

        let (is_sub, is_vip, is_mod) = extract_badge_roles(badges);
        let now = now_unix_ms();
        let cfg = self.community_config();

        let first_word = text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();

        let mut kw_changed = false;
        let mut updated_kw_val: Option<Value> = None;
        let mut stats_to_broadcast: Option<Value> = None;
        let mut giveaway_to_broadcast: Option<Value> = None;
        let mut chat_reply: Option<String> = None;
        let mut pending_wheel_spin = false;

        let cur = cfg.get("currency").cloned().unwrap_or_else(|| json!({}));
        let cur_enabled = cur.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
        let cur_name = cur
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("ComfyCoins")
            .to_string();
        let earn_base = cur.get("earnPerMessage").and_then(|v| v.as_u64()).unwrap_or(10);
        let earn_cd_ms = cur
            .get("earnCooldownSec")
            .and_then(|v| v.as_u64())
            .unwrap_or(30)
            .saturating_mul(1000);
        let cur_sub_mult = cur.get("subMultiplier").and_then(|v| v.as_f64()).unwrap_or(2.0);
        let cur_vip_mult = cur.get("vipMultiplier").and_then(|v| v.as_f64()).unwrap_or(1.5);
        let points_cmd = cur
            .get("pointsCommand")
            .and_then(|v| v.as_str())
            .unwrap_or("!puntos")
            .trim()
            .to_ascii_lowercase();
        let top_cmd = cur
            .get("topCommand")
            .and_then(|v| v.as_str())
            .unwrap_or("!top")
            .trim()
            .to_ascii_lowercase();

        let ga = cfg.get("giveaway").cloned().unwrap_or_else(|| json!({}));
        let ga_open = ga.get("isOpen").and_then(|v| v.as_bool()).unwrap_or(false);
        let ga_keyword = ga
            .get("keyword")
            .and_then(|v| v.as_str())
            .unwrap_or("!participar")
            .trim()
            .to_ascii_lowercase();
        let ga_sub_mult = ga.get("subMultiplier").and_then(|v| v.as_f64()).unwrap_or(2.0);
        let ga_vip_mult = ga.get("vipMultiplier").and_then(|v| v.as_f64()).unwrap_or(1.5);
        let excluded_bots: HashSet<String> = ga
            .get("excludedBots")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_ascii_lowercase()))
                    .collect()
            })
            .unwrap_or_default();

        let cs = cfg.get("chatStats").cloned().unwrap_or_else(|| json!({}));
        let min_word_len = cs
            .get("minWordLen")
            .and_then(|v| v.as_u64())
            .unwrap_or(3)
            .clamp(2, 12) as usize;
        let ignored_words: HashSet<String> = cs
            .get("ignoredWords")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_ascii_lowercase()))
                    .collect()
            })
            .unwrap_or_default();
        let mut kw_counters = cs
            .get("keywordCounters")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let wheel = cfg.get("wheel").cloned().unwrap_or_else(|| json!({}));
        let wheel_enabled = wheel.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
        let wheel_cmd_enabled = wheel
            .get("chatCommandEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let wheel_cmd = wheel
            .get("chatCommand")
            .and_then(|v| v.as_str())
            .unwrap_or("!ruleta")
            .trim()
            .to_ascii_lowercase();
        let wheel_cost = wheel.get("chatCost").and_then(|v| v.as_u64()).unwrap_or(0);
        let wheel_perm = wheel
            .get("chatPermission")
            .and_then(|v| v.as_str())
            .unwrap_or("everyone")
            .to_ascii_lowercase();
        let wheel_cd_ms = wheel
            .get("chatCooldownSec")
            .and_then(|v| v.as_u64())
            .unwrap_or(15)
            .saturating_mul(1000);

        let is_bot = excluded_bots.contains(&user_key);

        {
            let Ok(mut rt) = self.runtime.lock() else {
                return None;
            };

            // 1) Track active chatter
            if !is_bot {
                if rt.active_chatters.len() >= MAX_ACTIVE_CHATTERS
                    && !rt.active_chatters.contains_key(&user_key)
                {
                    if let Some(oldest_k) = rt
                        .active_chatters
                        .iter()
                        .min_by_key(|(_, v)| v.last_seen_ms)
                        .map(|(k, _)| k.clone())
                    {
                        rt.active_chatters.remove(&oldest_k);
                    }
                }
                rt.active_chatters.insert(
                    user_key.clone(),
                    ActiveChatter {
                        username: user_key.clone(),
                        display_name: display_name.to_string(),
                        platform: plat_norm.clone(),
                        is_sub,
                        is_vip,
                        is_mod,
                        last_seen_ms: now,
                    },
                );
            }

            // 2) Award local community currency
            if cur_enabled && !is_bot && earn_base > 0 {
                let last_t = rt.last_earn_ms.get(&user_key).copied().unwrap_or(0);
                if now.saturating_sub(last_t) >= earn_cd_ms {
                    rt.last_earn_ms.insert(user_key.clone(), now);
                    if rt.last_earn_ms.len() > MAX_ACTIVE_CHATTERS {
                        rt.last_earn_ms.retain(|_, t| now.saturating_sub(*t) < 3_600_000);
                    }
                    let mult = if is_sub {
                        cur_sub_mult.max(1.0)
                    } else if is_vip {
                        cur_vip_mult.max(1.0)
                    } else {
                        1.0
                    };
                    let gained = ((earn_base as f64) * mult).round() as u64;
                    let current_bal = Self::user_balance_locked(&cfg, &rt, &user_key);
                    rt.pending_balances
                        .insert(user_key.clone(), current_bal.saturating_add(gained));
                    rt.balances_dirty = true;
                }
            }

            // 3) Count messages, emotes, words & keyword counters
            if !is_bot {
                rt.total_messages = rt.total_messages.saturating_add(1);

                for tok in tokens {
                    if tok.get("type").and_then(|v| v.as_str()) == Some("emote") {
                        let name = tok.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        if name.is_empty() {
                            continue;
                        }
                        let url = tok.get("url").and_then(|v| v.as_str()).unwrap_or("");
                        let provider = tok.get("provider").and_then(|v| v.as_str()).unwrap_or("emote");
                        if rt.emote_counts.len() >= MAX_EMOTE_COUNTS
                            && !rt.emote_counts.contains_key(name)
                        {
                            if let Some(min_k) = rt
                                .emote_counts
                                .iter()
                                .min_by_key(|(_, v)| v.count)
                                .map(|(k, _)| k.clone())
                            {
                                rt.emote_counts.remove(&min_k);
                            }
                        }
                        rt.emote_counts
                            .entry(name.to_string())
                            .and_modify(|s| s.count = s.count.saturating_add(1))
                            .or_insert_with(|| EmoteStat {
                                name: name.to_string(),
                                url: url.to_string(),
                                provider: provider.to_string(),
                                count: 1,
                            });
                    }
                }

                // Collect normalized tokens for words & keyword counters (ignoring emote-only tokens)
                let plain_words: Vec<String> = text
                    .split_whitespace()
                    .filter(|w| !w.starts_with("http://") && !w.starts_with("https://") && !w.starts_with('!'))
                    .map(clean_word_token)
                    .filter(|w| !w.is_empty())
                    .collect();

                let emote_names_lower: HashSet<String> = tokens
                    .iter()
                    .filter(|t| t.get("type").and_then(|v| v.as_str()) == Some("emote"))
                    .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(|s| s.to_ascii_lowercase()))
                    .collect();

                for w in &plain_words {
                    if emote_names_lower.contains(w) {
                        continue;
                    }
                    if w.chars().count() >= min_word_len
                        && !DEFAULT_STOP_WORDS.contains(&w.as_str())
                        && !ignored_words.contains(w)
                    {
                        if rt.word_counts.len() >= MAX_WORD_COUNTS
                            && !rt.word_counts.contains_key(w)
                        {
                            if let Some(min_k) = rt
                                .word_counts
                                .iter()
                                .min_by_key(|(_, c)| **c)
                                .map(|(k, _)| k.clone())
                            {
                                rt.word_counts.remove(&min_k);
                            }
                        }
                        *rt.word_counts.entry(w.clone()).or_insert(0) += 1;
                    }
                }

                if !plain_words.is_empty() && !kw_counters.is_empty() {
                    let word_set: HashSet<&str> = plain_words.iter().map(|s| s.as_str()).collect();
                    for kw in &mut kw_counters {
                        let matched = kw
                            .get("words")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter().any(|x| {
                                    x.as_str()
                                        .map(|s| word_set.contains(s.trim().to_ascii_lowercase().as_str()))
                                        .unwrap_or(false)
                                })
                            })
                            .unwrap_or(false);
                        if matched {
                            let prev = kw.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                            if let Some(obj) = kw.as_object_mut() {
                                obj.insert("count".to_string(), json!(prev.saturating_add(1)));
                            }
                            kw_changed = true;
                        }
                    }
                    if kw_changed {
                        updated_kw_val = Some(Value::Array(kw_counters.clone()));
                    }
                }

                if kw_changed || rt.last_stats_broadcast.elapsed() >= Duration::from_millis(450) {
                    rt.last_stats_broadcast = Instant::now();
                    let mut cfg_for_stats = cfg.clone();
                    if let Some(ref new_kw) = updated_kw_val {
                        if let Some(cso) = cfg_for_stats.get_mut("chatStats").and_then(|v| v.as_object_mut()) {
                            cso.insert("keywordCounters".to_string(), new_kw.clone());
                        }
                    }
                    stats_to_broadcast = Some(self.build_stats_payload(&cfg_for_stats, &rt));
                }
            }

            // 4) Giveaway keyword participation
            if ga_open && !is_bot && !ga_keyword.is_empty() && first_word == ga_keyword {
                let weight = if is_sub {
                    ga_sub_mult.max(1.0)
                } else if is_vip {
                    ga_vip_mult.max(1.0)
                } else {
                    1.0
                };
                if !rt.giveaway_entries.iter().any(|e| e.username == user_key) {
                    rt.giveaway_entries.push(GiveawayEntry {
                        username: user_key.clone(),
                        display_name: display_name.to_string(),
                        platform: plat_norm.clone(),
                        is_sub,
                        is_vip,
                        weight,
                    });
                    giveaway_to_broadcast = Some(json!({
                        "entries": Self::build_giveaway_entries_json(&rt),
                        "isOpen": ga_open
                    }));
                }
            }

            // 5) Currency commands (!puntos / !top)
            if cur_enabled && !points_cmd.is_empty() && first_word == points_cmd {
                let bal = Self::user_balance_locked(&cfg, &rt, &user_key);
                chat_reply = Some(format!("🪙 @{display_name}, tienes {bal} {cur_name}."));
            } else if cur_enabled && !top_cmd.is_empty() && first_word == top_cmd {
                let balances = self.merged_balances(&cfg, &rt);
                let mut lb: Vec<(String, u64)> = balances
                    .iter()
                    .filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n)))
                    .collect();
                lb.sort_by(|a, b| b.1.cmp(&a.1));
                let summary = lb
                    .into_iter()
                    .take(5)
                    .enumerate()
                    .map(|(i, (u, p))| format!("#{} {u} ({p})", i + 1))
                    .collect::<Vec<_>>()
                    .join(" · ");
                if !summary.is_empty() {
                    chat_reply = Some(format!("🏆 Top {cur_name}: {summary}"));
                }
            }

            // 6) Wheel chat command (!ruleta)
            if chat_reply.is_none()
                && wheel_enabled
                && wheel_cmd_enabled
                && !wheel_cmd.is_empty()
                && first_word == wheel_cmd
            {
                let allowed = match wheel_perm.as_str() {
                    "mod" => is_mod,
                    "vip" => is_vip || is_mod,
                    "sub" => is_sub || is_vip || is_mod,
                    _ => true,
                };
                if allowed {
                    let last_spin = rt.wheel_cooldowns_ms.get(&user_key).copied().unwrap_or(0);
                    if now.saturating_sub(last_spin) >= wheel_cd_ms {
                        let current_bal = Self::user_balance_locked(&cfg, &rt, &user_key);
                        if wheel_cost > 0 && cur_enabled && current_bal < wheel_cost {
                            chat_reply = Some(format!(
                                "🎡 @{display_name}, necesitas {wheel_cost} {cur_name} para girar (tienes {current_bal})."
                            ));
                        } else {
                            if wheel_cost > 0 && cur_enabled {
                                rt.pending_balances
                                    .insert(user_key.clone(), current_bal.saturating_sub(wheel_cost));
                                rt.balances_dirty = true;
                            }
                            rt.wheel_cooldowns_ms.insert(user_key.clone(), now);
                            if rt.wheel_cooldowns_ms.len() > MAX_ACTIVE_CHATTERS {
                                rt.wheel_cooldowns_ms
                                    .retain(|_, t| now.saturating_sub(*t) < 3_600_000);
                            }
                            pending_wheel_spin = true;
                        }
                    }
                }
            }

            self.flush_pending_balances_locked(&cfg, &mut rt, pending_wheel_spin);
        }

        if let Some(new_kw) = updated_kw_val {
            self.state.update_companion(&json!({
                "community": {
                    "chatStats": {
                        "keywordCounters": new_kw
                    }
                }
            }));
        }
        if let Some(st) = stats_to_broadcast {
            self.state.ws_hub.broadcast("community:stats", st);
        }
        if let Some(ga_ev) = giveaway_to_broadcast {
            self.state.ws_hub.broadcast("giveaway:update", ga_ev);
        }
        if pending_wheel_spin {
            if let Ok((_, spin_reply)) = self.spin_wheel(display_name, "chat") {
                return spin_reply;
            }
        }
        chat_reply
    }

    fn user_balance_locked(cfg: &Value, rt: &CommunityRuntime, user_key: &str) -> u64 {
        if let Some(&val) = rt.pending_balances.get(user_key) {
            return val;
        }
        cfg.get("currency")
            .and_then(|c| c.get("balances"))
            .and_then(|b| b.get(user_key))
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
    }

    // ==================== GIVEAWAY ACTIONS ====================
    pub fn set_giveaway_open(&self, open: bool) -> Value {
        self.state.update_companion(&json!({
            "community": {
                "giveaway": {
                    "isOpen": open
                }
            }
        }));
        let snap = self.snapshot();
        self.state.ws_hub.broadcast(
            "giveaway:update",
            json!({
                "entries": snap.get("giveawayEntries").cloned().unwrap_or_else(|| json!([])),
                "isOpen": open
            }),
        );
        self.state.ws_hub.broadcast("community:update", snap.clone());
        snap
    }

    pub fn clear_giveaway(&self) -> Value {
        if let Ok(mut rt) = self.runtime.lock() {
            rt.giveaway_entries.clear();
        }
        let snap = self.snapshot();
        self.state.ws_hub.broadcast(
            "giveaway:update",
            json!({
                "entries": [],
                "isOpen": snap.pointer("/config/giveaway/isOpen").and_then(|v| v.as_bool()).unwrap_or(false)
            }),
        );
        self.state.ws_hub.broadcast("community:update", snap.clone());
        snap
    }

    pub fn add_giveaway_entry_manual(&self, display_name: &str, is_sub: bool, is_vip: bool) -> Value {
        let clean = display_name.trim().trim_start_matches('@');
        if !clean.is_empty() {
            let cfg = self.community_config();
            let sub_m = cfg.pointer("/giveaway/subMultiplier").and_then(|v| v.as_f64()).unwrap_or(2.0).max(1.0);
            let vip_m = cfg.pointer("/giveaway/vipMultiplier").and_then(|v| v.as_f64()).unwrap_or(1.5).max(1.0);
            let weight = if is_sub { sub_m } else if is_vip { vip_m } else { 1.0 };
            let key = clean.to_ascii_lowercase();
            if let Ok(mut rt) = self.runtime.lock() {
                if !rt.giveaway_entries.iter().any(|e| e.username == key) {
                    rt.giveaway_entries.push(GiveawayEntry {
                        username: key,
                        display_name: clean.to_string(),
                        platform: "manual".to_string(),
                        is_sub,
                        is_vip,
                        weight,
                    });
                }
            }
        }
        let snap = self.snapshot();
        self.state.ws_hub.broadcast(
            "giveaway:update",
            json!({
                "entries": snap.get("giveawayEntries").cloned().unwrap_or_else(|| json!([])),
                "isOpen": snap.pointer("/config/giveaway/isOpen").and_then(|v| v.as_bool()).unwrap_or(false)
            }),
        );
        self.state.ws_hub.broadcast("community:update", snap.clone());
        snap
    }

    pub fn remove_giveaway_entry(&self, username: &str) -> Value {
        let key = username.trim().to_ascii_lowercase();
        if let Ok(mut rt) = self.runtime.lock() {
            rt.giveaway_entries.retain(|e| e.username != key);
        }
        let snap = self.snapshot();
        self.state.ws_hub.broadcast(
            "giveaway:update",
            json!({
                "entries": snap.get("giveawayEntries").cloned().unwrap_or_else(|| json!([])),
                "isOpen": snap.pointer("/config/giveaway/isOpen").and_then(|v| v.as_bool()).unwrap_or(false)
            }),
        );
        self.state.ws_hub.broadcast("community:update", snap.clone());
        snap
    }

    pub fn import_active_chatters(&self) -> (Value, usize) {
        let cfg = self.community_config();
        let sub_m = cfg.pointer("/giveaway/subMultiplier").and_then(|v| v.as_f64()).unwrap_or(2.0).max(1.0);
        let vip_m = cfg.pointer("/giveaway/vipMultiplier").and_then(|v| v.as_f64()).unwrap_or(1.5).max(1.0);
        let bots: HashSet<String> = cfg
            .pointer("/giveaway/excludedBots")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase())).collect())
            .unwrap_or_default();

        let mut added = 0usize;
        if let Ok(mut rt) = self.runtime.lock() {
            let existing: HashSet<String> = rt.giveaway_entries.iter().map(|e| e.username.clone()).collect();
            let to_add: Vec<GiveawayEntry> = rt
                .active_chatters
                .values()
                .filter(|c| !bots.contains(&c.username) && !existing.contains(&c.username))
                .map(|c| {
                    let weight = if c.is_sub { sub_m } else if c.is_vip { vip_m } else { 1.0 };
                    GiveawayEntry {
                        username: c.username.clone(),
                        display_name: c.display_name.clone(),
                        platform: c.platform.clone(),
                        is_sub: c.is_sub,
                        is_vip: c.is_vip,
                        weight,
                    }
                })
                .collect();
            added = to_add.len();
            rt.giveaway_entries.extend(to_add);
        }
        let snap = self.snapshot();
        self.state.ws_hub.broadcast(
            "giveaway:update",
            json!({
                "entries": snap.get("giveawayEntries").cloned().unwrap_or_else(|| json!([])),
                "isOpen": snap.pointer("/config/giveaway/isOpen").and_then(|v| v.as_bool()).unwrap_or(false)
            }),
        );
        self.state.ws_hub.broadcast("community:update", snap.clone());
        (snap, added)
    }

    pub fn import_external_chatters(&self, chatters: &[Value]) -> (Value, usize) {
        let cfg = self.community_config();
        let bots: HashSet<String> = cfg
            .pointer("/giveaway/excludedBots")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase())).collect())
            .unwrap_or_default();

        let mut added = 0usize;
        if let Ok(mut rt) = self.runtime.lock() {
            let mut existing: HashSet<String> = rt.giveaway_entries.iter().map(|e| e.username.clone()).collect();
            for ch in chatters {
                let login = ch
                    .get("user_login")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let display_name = ch
                    .get("user_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&login)
                    .trim()
                    .to_string();
                let platform = ch
                    .get("platform")
                    .and_then(|v| v.as_str())
                    .unwrap_or("twitch")
                    .to_string();
                if login.is_empty() || bots.contains(&login) || existing.contains(&login) {
                    continue;
                }
                existing.insert(login.clone());
                rt.giveaway_entries.push(GiveawayEntry {
                    username: login,
                    display_name,
                    platform,
                    is_sub: false,
                    is_vip: false,
                    weight: 1.0,
                });
                added += 1;
            }
        }
        let snap = self.snapshot();
        self.state.ws_hub.broadcast(
            "giveaway:update",
            json!({
                "entries": snap.get("giveawayEntries").cloned().unwrap_or_else(|| json!([])),
                "isOpen": snap.pointer("/config/giveaway/isOpen").and_then(|v| v.as_bool()).unwrap_or(false)
            }),
        );
        self.state.ws_hub.broadcast("community:update", snap.clone());
        (snap, added)
    }

    pub fn draw_giveaway_winner(&self, reroll: bool) -> Result<(Value, Option<String>), String> {
        let cfg = self.community_config();
        let ga = cfg.get("giveaway").cloned().unwrap_or_else(|| json!({}));

        let (winner, reel) = {
            let Ok(rt) = self.runtime.lock() else {
                return Err("No se pudo acceder a la lista de participantes.".to_string());
            };
            if rt.giveaway_entries.is_empty() {
                return Err("No hay participantes en el sorteo.".to_string());
            }
            let total_w: f64 = rt.giveaway_entries.iter().map(|e| e.weight.max(0.1)).sum();
            let mut roll = self.next_rand_unit() * total_w;
            let mut pick_idx = 0usize;
            for (i, e) in rt.giveaway_entries.iter().enumerate() {
                let w = e.weight.max(0.1);
                if roll <= w {
                    pick_idx = i;
                    break;
                }
                roll -= w;
                pick_idx = i;
            }
            let win = rt.giveaway_entries[pick_idx].clone();
            let names: Vec<String> = rt
                .giveaway_entries
                .iter()
                .take(80)
                .map(|e| e.display_name.clone())
                .collect();
            (win, names)
        };

        let draw_id = format!("draw-{}", now_unix_ms());
        let entry = json!({
            "id": draw_id,
            "winner": winner.display_name,
            "username": winner.username,
            "platform": winner.platform,
            "reroll": reroll,
            "ts": now_unix_ms()
        });

        let mut history = ga
            .get("winnersHistory")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        history.insert(0, entry);
        history.truncate(MAX_WINNERS_HISTORY);

        self.state.update_companion(&json!({
            "community": {
                "giveaway": {
                    "winnersHistory": history
                }
            }
        }));

        let payload = json!({
            "drawId": draw_id,
            "winner": {
                "username": winner.username,
                "displayName": winner.display_name,
                "platform": winner.platform,
                "isSub": winner.is_sub,
                "isVip": winner.is_vip
            },
            "reel": reel,
            "reroll": reroll,
            "giveawayConfig": ga
        });
        self.state.ws_hub.broadcast("giveaway:draw", payload.clone());
        self.state.ws_hub.broadcast("community:update", self.snapshot());

        let announce = ga.get("announceInChat").and_then(|v| v.as_bool()).unwrap_or(true);
        let chat_reply = if announce {
            let prefix = if reroll { "🔁 ¡Nuevo sorteo! " } else { "🎉 " };
            Some(format!(
                "{prefix}¡Felicidades @{}{} ganó el sorteo!",
                winner.display_name,
                if reroll { "" } else { "" }
            ))
        } else {
            None
        };

        Ok((payload, chat_reply))
    }

    // ==================== CURRENCY & STATS ACTIONS ====================
    pub fn adjust_points(&self, username: &str, amount: i64, set_exact: bool) -> Result<Value, String> {
        let key = username.trim().trim_start_matches('@').to_ascii_lowercase();
        if key.is_empty() {
            return Err("Ingresa un nombre de usuario.".to_string());
        }
        let cfg = self.community_config();
        {
            let Ok(mut rt) = self.runtime.lock() else {
                return Err("Lock poisoned".to_string());
            };
            let current = Self::user_balance_locked(&cfg, &rt, &key);
            let next = if set_exact {
                amount.max(0) as u64
            } else {
                (current as i64).saturating_add(amount).max(0) as u64
            };
            rt.pending_balances.insert(key, next);
            rt.balances_dirty = true;
            self.flush_pending_balances_locked(&cfg, &mut rt, true);
        }
        let snap = self.snapshot();
        self.state.ws_hub.broadcast("community:update", snap.clone());
        Ok(snap)
    }

    pub fn reset_all_points(&self) -> Value {
        if let Ok(mut rt) = self.runtime.lock() {
            rt.pending_balances.clear();
            rt.balances_dirty = false;
        }
        self.state.update_companion(&json!({
            "community": {
                "currency": {
                    "balances": {}
                }
            }
        }));
        let snap = self.snapshot();
        self.state.ws_hub.broadcast("community:update", snap.clone());
        snap
    }

    pub fn adjust_keyword(&self, id: &str, delta: i64, reset: bool) -> Value {
        let cfg = self.community_config();
        let mut list = cfg
            .pointer("/chatStats/keywordCounters")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for kw in &mut list {
            if kw.get("id").and_then(|v| v.as_str()) == Some(id) {
                let prev = kw.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                let next = if reset {
                    0
                } else {
                    (prev as i64).saturating_add(delta).max(0) as u64
                };
                if let Some(obj) = kw.as_object_mut() {
                    obj.insert("count".to_string(), json!(next));
                }
            }
        }
        self.state.update_companion(&json!({
            "community": {
                "chatStats": {
                    "keywordCounters": list
                }
            }
        }));
        let snap = self.snapshot();
        if let Some(st) = snap.get("stats") {
            self.state.ws_hub.broadcast("community:stats", st.clone());
        }
        self.state.ws_hub.broadcast("community:update", snap.clone());
        snap
    }

    pub fn reset_session_stats(&self) -> Value {
        let cfg = self.community_config();
        let mut kw_list = cfg
            .pointer("/chatStats/keywordCounters")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for kw in &mut kw_list {
            if let Some(obj) = kw.as_object_mut() {
                obj.insert("count".to_string(), json!(0));
            }
        }
        if let Ok(mut rt) = self.runtime.lock() {
            rt.emote_counts.clear();
            rt.word_counts.clear();
            rt.total_messages = 0;
            rt.best_combo = BestCombo {
                emote_name: String::new(),
                emote_url: String::new(),
                count: 0,
            };
        }
        self.state.update_companion(&json!({
            "community": {
                "chatStats": {
                    "keywordCounters": kw_list
                }
            }
        }));
        let snap = self.snapshot();
        if let Some(st) = snap.get("stats") {
            self.state.ws_hub.broadcast("community:stats", st.clone());
        }
        self.state.ws_hub.broadcast("community:update", snap.clone());
        snap
    }
}

fn extract_badge_roles(badges: &Value) -> (bool, bool, bool) {
    let mut is_sub = false;
    let mut is_vip = false;
    let mut is_mod = false;
    if let Some(arr) = badges.as_array() {
        for b in arr {
            let id = b
                .get("type")
                .or_else(|| b.get("id"))
                .or_else(|| b.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            match id.as_str() {
                "subscriber" | "founder" | "member" | "sponsor" | "og" | "prime" => is_sub = true,
                "vip" | "verified" | "sub_gifter" => is_vip = true,
                "moderator" | "broadcaster" | "owner" | "staff" => is_mod = true,
                _ => {}
            }
        }
    }
    (is_sub, is_vip, is_mod)
}

fn clean_word_token(raw: &str) -> String {
    raw.trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_hub::WsHub;

    fn test_engine() -> CommunityEngine {
        let dir = std::env::temp_dir().join(format!("comfy_community_test_{}", now_unix_ms()));
        let ws = Arc::new(WsHub::new());
        let state = Arc::new(AppState::load(dir, PathBuf::new(), Vec::new(), ws));
        CommunityEngine::new(state)
    }

    use std::path::PathBuf;

    #[test]
    fn wheel_spin_picks_valid_segment_and_records_history() {
        let engine = test_engine();
        let (ev, reply) = engine.spin_wheel("TestViewer", "dashboard").unwrap();
        assert!(ev.get("segment").is_some());
        assert!(reply.unwrap_or_default().contains("TestViewer"));
        let snap = engine.snapshot();
        let hist = snap.pointer("/config/wheel/history").and_then(|v| v.as_array()).unwrap();
        assert_eq!(hist.len(), 1);
    }

    #[test]
    fn wheel_distribution_is_balanced_and_avoids_back_to_back_repeat() {
        let engine = test_engine();
        let cfg = engine.community_config();
        let segs = cfg
            .pointer("/wheel/segments")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap();
        assert_eq!(segs.len(), 6);

        // Distribution check across 6,000 draws with avoidRepeat disabled
        let mut counts = vec![0usize; segs.len()];
        for _ in 0..6000 {
            let idx = engine.pick_weighted_wheel_index(&segs, false, None, None);
            counts[idx] += 1;
        }
        for (i, c) in counts.iter().enumerate() {
            let pct = (*c as f64) * 100.0 / 6000.0;
            assert!(
                (13.0..=20.0).contains(&pct),
                "segment {i} skewed: {c}/6000 ({pct:.2}%)"
            );
        }

        // Anti-repeat check across 40 consecutive spins
        let mut prev_id: Option<String> = None;
        for _ in 0..40 {
            let (ev, _) = engine.spin_wheel("RepeatTest", "dashboard").unwrap();
            let cur_id = ev
                .pointer("/segment/id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(ref pid) = prev_id {
                assert_ne!(&cur_id, pid, "wheel repeated segment {cur_id} back-to-back");
            }
            prev_id = Some(cur_id);
        }
    }

    #[test]
    fn chat_tracks_words_emotes_keywords_and_currency() {
        let engine = test_engine();
        let tokens = vec![
            json!({ "type": "emote", "name": "catJAM", "url": "https://example.com/catjam.webp", "provider": "7tv" }),
        ];
        let badges = json!([{ "id": "subscriber" }]);
        let _ = engine.on_chat_message("twitch", "alice", "Alice", "catJAM gg victoria victoria", &tokens, &badges);
        let snap = engine.snapshot();
        assert_eq!(snap.pointer("/stats/totalMessages").and_then(|v| v.as_u64()), Some(1));
        assert_eq!(
            snap.pointer("/stats/topEmotes/0/name").and_then(|v| v.as_str()),
            Some("catJAM")
        );
        assert_eq!(
            snap.pointer("/stats/topWords/0/word").and_then(|v| v.as_str()),
            Some("victoria")
        );
        let gg_count = snap
            .pointer("/stats/keywordCounters")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.iter().find(|k| k.get("id").and_then(|v| v.as_str()) == Some("kw-gg")))
            .and_then(|k| k.get("count"))
            .and_then(|v| v.as_u64());
        assert_eq!(gg_count, Some(1));
        let pts_reply = engine
            .on_chat_message("twitch", "alice", "Alice", "!puntos", &[], &badges)
            .unwrap_or_default();
        assert!(pts_reply.contains("20 ComfyCoins"), "unexpected reply: {pts_reply}");
    }

    #[test]
    fn giveaway_excludes_bots_and_draws_weighted_winner() {
        let engine = test_engine();
        engine.set_giveaway_open(true);
        let _ = engine.on_chat_message("twitch", "nightbot", "Nightbot", "!participar", &[], &json!([]));
        let _ = engine.on_chat_message("kick", "botrix", "BotRix", "!participar", &[], &json!([]));
        let _ = engine.on_chat_message("twitch", "bob", "Bob", "!participar", &[], &json!([{ "id": "subscriber" }]));
        let snap = engine.snapshot();
        let entries = snap.get("giveawayEntries").and_then(|v| v.as_array()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].get("username").and_then(|v| v.as_str()), Some("bob"));
        assert_eq!(entries[0].get("platform").and_then(|v| v.as_str()), Some("twitch"));
        let (draw, _) = engine.draw_giveaway_winner(false).unwrap();
        assert_eq!(draw.pointer("/winner/username").and_then(|v| v.as_str()), Some("bob"));
    }

    #[test]
    fn multiplatform_users_share_stats_currency_and_giveaway() {
        let engine = test_engine();
        engine.set_giveaway_open(true);
        let _ = engine.on_chat_message("twitch", "twuser", "TwUser", "!participar hola gg", &[], &json!([{ "type": "subscriber" }]));
        let _ = engine.on_chat_message("kick", "kickuser", "KickUser", "!participar gg epico", &[], &json!([{ "type": "og" }]));
        let _ = engine.on_chat_message("youtube", "ytuser", "YtUser", "!participar miembro", &[], &json!([{ "type": "member" }]));

        let snap = engine.snapshot();
        assert_eq!(snap.pointer("/stats/totalMessages").and_then(|v| v.as_u64()), Some(3));
        let entries = snap.get("giveawayEntries").and_then(|v| v.as_array()).unwrap();
        assert_eq!(entries.len(), 3);
        let platforms: HashSet<&str> = entries
            .iter()
            .filter_map(|e| e.get("platform").and_then(|v| v.as_str()))
            .collect();
        assert!(platforms.contains("twitch"));
        assert!(platforms.contains("kick"));
        assert!(platforms.contains("youtube"));
        // Kick OG and YouTube Member should receive subscriber multiplier (2.0)
        for e in entries {
            assert_eq!(e.get("weight").and_then(|v| v.as_f64()), Some(2.0));
        }
    }
}

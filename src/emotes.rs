use crate::community::CommunityEngine;
use crate::state::{now_unix_ms, AppState};
use crate::winhttp_client::http_request;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

#[derive(Debug, Clone)]
pub struct EmoteDef {
    pub name: String,
    pub provider: String,
    pub url: String,
}

#[derive(Debug, Clone)]
struct ComboEntry {
    count: usize,
    last_time_ms: u64,
}

pub struct EmoteEngine {
    emotes: RwLock<HashMap<String, EmoteDef>>,
    combos: Mutex<HashMap<String, ComboEntry>>,
    counts: Mutex<(usize, usize, usize)>, // (7tv, bttv, ffz)
    community: Mutex<Option<Arc<CommunityEngine>>>,
}

const BUILTIN_EMOTES: [(&str, &str, &str); 10] = [
    ("PogChamp", "twitch", "https://static-cdn.jtvnw.net/emoticons/v2/305954156/default/dark/2.0"),
    ("Kappa", "twitch", "https://static-cdn.jtvnw.net/emoticons/v2/25/default/dark/2.0"),
    ("LUL", "twitch", "https://static-cdn.jtvnw.net/emoticons/v2/425618/default/dark/2.0"),
    ("BibleThump", "twitch", "https://static-cdn.jtvnw.net/emoticons/v2/86/default/dark/2.0"),
    ("VoHiYo", "twitch", "https://static-cdn.jtvnw.net/emoticons/v2/81274/default/dark/2.0"),
    ("HeyGuys", "twitch", "https://static-cdn.jtvnw.net/emoticons/v2/30259/default/dark/2.0"),
    ("DinoDance", "twitch", "https://static-cdn.jtvnw.net/emoticons/v2/emotesv2_dcd06b30a5c24f6eb871e8f5edbd44f7/default/dark/2.0"),
    ("catJAM", "7tv", "https://cdn.betterttv.net/emote/5f1b0186cf6d2144653d2970/2x.webp"),
    ("KEKW", "bttv", "https://cdn.betterttv.net/emote/5e9c6c187e090362f8b0b9e8/2x.webp"),
    ("pepeD", "bttv", "https://cdn.betterttv.net/emote/5b1740221c5a6065a7bad4b5/2x.webp"),
];

impl EmoteEngine {
    pub fn new() -> Self {
        let mut map = HashMap::new();
        insert_builtins_into(&mut map);
        Self {
            emotes: RwLock::new(map),
            combos: Mutex::new(HashMap::new()),
            counts: Mutex::new((0, 0, 0)),
            community: Mutex::new(None),
        }
    }

    pub fn set_community(&self, community: Arc<CommunityEngine>) {
        if let Ok(mut g) = self.community.lock() {
            *g = Some(community);
        }
    }

    pub fn spawn_load_all(self: &Arc<Self>, state: Arc<AppState>) {
        let engine = Arc::clone(self);
        std::thread::Builder::new()
            .name("emotes-loader".to_string())
            .spawn(move || {
                let channel_id = state
                    .companion_snapshot()
                    .get("channelId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("27358087")
                    .to_string();
                engine.load_all(&channel_id, &state);
            })
            .ok();
    }

    pub fn load_all(self: &Arc<Self>, channel_id: &str, state: &AppState) {
        if let Ok(mut c) = self.counts.lock() {
            *c = (0, 0, 0);
        }
        let initial_total = self.emotes.read().map(|m| m.len()).unwrap_or(0);
        state.update_runtime_status(|st| {
            st.emotes_loaded = initial_total;
        });

        let ch_7tv = channel_id.to_string();
        let h1 = std::thread::spawn(move || {
            let mut list = Vec::new();
            let mut c = 0usize;
            if let Some(v) = fetch_json("https://7tv.io/v3/emote-sets/global") {
                if let Some(arr) = v.get("emotes").and_then(|e| e.as_array()) {
                    c += collect_7tv_list(arr, &mut list);
                }
            }
            if let Some(v) = fetch_json(&format!("https://7tv.io/v3/users/twitch/{ch_7tv}")) {
                if let Some(arr) = v
                    .get("emote_set")
                    .and_then(|s| s.get("emotes"))
                    .and_then(|e| e.as_array())
                {
                    c += collect_7tv_list(arr, &mut list);
                }
            }
            (c, list)
        });

        let ch_bttv = channel_id.to_string();
        let h2 = std::thread::spawn(move || {
            let mut list = Vec::new();
            let mut c = 0usize;
            if let Some(v) = fetch_json("https://api.betterttv.net/3/cached/emotes/global") {
                if let Some(arr) = v.as_array() {
                    c += collect_bttv_list(arr, &mut list);
                }
            }
            if let Some(v) = fetch_json(&format!(
                "https://api.betterttv.net/3/cached/users/twitch/{ch_bttv}"
            )) {
                if let Some(arr) = v.get("channelEmotes").and_then(|e| e.as_array()) {
                    c += collect_bttv_list(arr, &mut list);
                }
                if let Some(arr) = v.get("sharedEmotes").and_then(|e| e.as_array()) {
                    c += collect_bttv_list(arr, &mut list);
                }
            }
            (c, list)
        });

        let ch_ffz = channel_id.to_string();
        let h3 = std::thread::spawn(move || {
            let mut list = Vec::new();
            let mut c = 0usize;
            if let Some(v) = fetch_json("https://api.frankerfacez.com/v1/set/global") {
                c += collect_ffz_sets(&v, &mut list);
            }
            if let Some(v) = fetch_json(&format!(
                "https://api.frankerfacez.com/v1/room/id/{ch_ffz}"
            )) {
                c += collect_ffz_sets(&v, &mut list);
            }
            (c, list)
        });

        let (c_7tv, list_7tv) = h1.join().unwrap_or_default();
        let (c_bttv, list_bttv) = h2.join().unwrap_or_default();
        let (c_ffz, list_ffz) = h3.join().unwrap_or_default();

        let mut fresh = HashMap::with_capacity(BUILTIN_EMOTES.len() + list_ffz.len() + list_bttv.len() + list_7tv.len());
        insert_builtins_into(&mut fresh);
        for (k, v) in list_ffz {
            fresh.insert(k, v);
        }
        for (k, v) in list_bttv {
            fresh.insert(k, v);
        }
        for (k, v) in list_7tv {
            fresh.insert(k, v);
        }

        let total = fresh.len();
        if let Ok(mut guard) = self.emotes.write() {
            *guard = fresh;
        }
        if let Ok(mut c) = self.counts.lock() {
            *c = (c_7tv, c_bttv, c_ffz);
        }
        state.update_runtime_status(|st| {
            st.emotes_loaded = total;
            st.emote_counts = (c_7tv, c_bttv, c_ffz);
        });
    }

    pub fn get_emote(&self, name: &str) -> Option<EmoteDef> {
        self.emotes.read().ok()?.get(name).cloned()
    }

    pub fn tokenize(&self, text: &str, twitch_emotes_tag: &str, state: &AppState) -> Vec<Value> {
        let mut native_ranges: Vec<(usize, usize, String)> = Vec::new();
        if !twitch_emotes_tag.is_empty() {
            let char_count = text.chars().count();
            for group in twitch_emotes_tag.split('/') {
                let Some((emote_id, ranges_str)) = group.split_once(':') else {
                    continue;
                };
                for r in ranges_str.split(',') {
                    if let Some((s_str, e_str)) = r.split_once('-') {
                        if let (Ok(start), Ok(end)) =
                            (s_str.parse::<usize>(), e_str.parse::<usize>())
                        {
                            if end >= start && end < char_count {
                                native_ranges.push((start, end, emote_id.to_string()));
                            }
                        }
                    }
                }
            }
            native_ranges.sort_by_key(|r| r.0);
        }

        let mut tokens: Vec<Value> = Vec::new();
        let mut used_emotes: Vec<EmoteDef> = Vec::new();
        let mut pending_text = String::new();
        let third_party = self.emotes.read().ok();

        let tokenize_plain_span = |span: &str,
                                   pending_text: &mut String,
                                   tokens: &mut Vec<Value>,
                                   used_emotes: &mut Vec<EmoteDef>| {
            let mut pos = 0usize;
            let bytes = span.as_bytes();
            while pos < bytes.len() {
                let is_ws = span[pos..].chars().next().map(|c| c.is_whitespace()).unwrap_or(false);
                let mut end = pos;
                while end < bytes.len() {
                    let ch = span[end..].chars().next().unwrap();
                    if ch.is_whitespace() != is_ws {
                        break;
                    }
                    end += ch.len_utf8();
                }
                let part = &span[pos..end];
                pos = end;

                if is_ws {
                    pending_text.push_str(part);
                    continue;
                }

                if let Some(em) = third_party.as_ref().and_then(|m| m.get(part).cloned()) {
                    flush_text(&mut *pending_text, tokens);
                    tokens.push(json!({
                        "type": "emote",
                        "name": em.name,
                        "provider": em.provider,
                        "url": em.url
                    }));
                    used_emotes.push(em);
                } else {
                    pending_text.push_str(part);
                }
            }
        };

        if native_ranges.is_empty() {
            tokenize_plain_span(text, &mut pending_text, &mut tokens, &mut used_emotes);
        } else {
            let char_byte_offsets: Vec<usize> = text
                .char_indices()
                .map(|(b, _)| b)
                .chain(std::iter::once(text.len()))
                .collect();
            let mut cur_char = 0usize;
            for (start, end, emote_id) in native_ranges {
                if start < cur_char {
                    continue;
                }
                if start > cur_char {
                    let span = &text[char_byte_offsets[cur_char]..char_byte_offsets[start]];
                    tokenize_plain_span(span, &mut pending_text, &mut tokens, &mut used_emotes);
                }
                let code = &text[char_byte_offsets[start]..char_byte_offsets[end + 1]];
                let em = EmoteDef {
                    name: code.to_string(),
                    provider: "twitch".to_string(),
                    url: format!(
                        "https://static-cdn.jtvnw.net/emoticons/v2/{emote_id}/default/dark/2.0"
                    ),
                };
                flush_text(&mut pending_text, &mut tokens);
                tokens.push(json!({
                    "type": "emote",
                    "name": em.name,
                    "provider": em.provider,
                    "url": em.url
                }));
                used_emotes.push(em);
                cur_char = end + 1;
            }
            if cur_char + 1 < char_byte_offsets.len() {
                let tail = &text[char_byte_offsets[cur_char]..];
                tokenize_plain_span(tail, &mut pending_text, &mut tokens, &mut used_emotes);
            }
        }
        drop(third_party);
        flush_text(&mut pending_text, &mut tokens);

        if !used_emotes.is_empty() {
            self.process_combos(&used_emotes, state);
        }

        tokens
    }

    fn process_combos(&self, used_emotes: &[EmoteDef], state: &AppState) {
        let (window_ms, min_combo) = state.combo_config();
        let now = now_unix_ms();

        let mut per_msg: HashMap<String, (EmoteDef, usize)> = HashMap::new();
        for em in used_emotes {
            per_msg
                .entry(em.name.clone())
                .and_modify(|e| e.1 += 1)
                .or_insert_with(|| (em.clone(), 1));
        }

        let mut broadcasts: Vec<(EmoteDef, usize, usize)> = Vec::with_capacity(per_msg.len());
        {
            let Ok(mut cmap) = self.combos.lock() else {
                return;
            };
            if cmap.len() > 256 {
                cmap.retain(|_, v| now.saturating_sub(v.last_time_ms) <= window_ms);
            }
            for (name, (em, msg_count)) in per_msg {
                let count = match cmap.get(&name) {
                    Some(prev) if now.saturating_sub(prev.last_time_ms) <= window_ms => {
                        prev.count + msg_count
                    }
                    _ => msg_count,
                };
                cmap.insert(
                    name,
                    ComboEntry {
                        count,
                        last_time_ms: now,
                    },
                );
                broadcasts.push((em, msg_count, count));
            }
        }

        for (em, msg_count, total_count) in broadcasts {
            state.ws_hub.broadcast(
                "emote:burst",
                json!({
                    "emoteName": em.name,
                    "emoteUrl": em.url,
                    "provider": em.provider,
                    "amount": msg_count.min(8),
                    "comboCount": total_count
                }),
            );

            if total_count >= min_combo {
                let tier = if total_count >= 20 {
                    "GODLIKE SYNTH"
                } else if total_count >= 10 {
                    "ULTRA NEON"
                } else if total_count >= 5 {
                    "SUPER COMBO"
                } else {
                    "COMBO"
                };
                state.ws_hub.broadcast(
                    "emote:combo",
                    json!({
                        "emoteName": em.name,
                        "emoteUrl": em.url,
                        "provider": em.provider,
                        "count": total_count,
                        "tier": tier
                    }),
                );
                if let Ok(g) = self.community.lock() {
                    if let Some(ref comm) = *g {
                        comm.on_emote_combo(&em.name, &em.url, total_count);
                    }
                }
            }
        }
    }
}

fn insert_builtins_into(map: &mut HashMap<String, EmoteDef>) {
    for (name, provider, url) in BUILTIN_EMOTES {
        map.insert(
            name.to_string(),
            EmoteDef {
                name: name.to_string(),
                provider: provider.to_string(),
                url: url.to_string(),
            },
        );
    }
}

fn collect_7tv_list(arr: &[Value], out: &mut Vec<(String, EmoteDef)>) -> usize {
    let mut count = 0;
    for item in arr {
        if let (Some(name), Some(id)) = (
            item.get("name").and_then(|v| v.as_str()),
            item.get("id").and_then(|v| v.as_str()),
        ) {
            out.push((
                name.to_string(),
                EmoteDef {
                    name: name.to_string(),
                    provider: "7tv".to_string(),
                    url: format!("https://cdn.7tv.app/emote/{id}/2x.webp"),
                },
            ));
            count += 1;
        }
    }
    count
}

fn collect_bttv_list(arr: &[Value], out: &mut Vec<(String, EmoteDef)>) -> usize {
    let mut count = 0;
    for item in arr {
        if let (Some(code), Some(id)) = (
            item.get("code").and_then(|v| v.as_str()),
            item.get("id").and_then(|v| v.as_str()),
        ) {
            out.push((
                code.to_string(),
                EmoteDef {
                    name: code.to_string(),
                    provider: "bttv".to_string(),
                    url: format!("https://cdn.betterttv.net/emote/{id}/2x.webp"),
                },
            ));
            count += 1;
        }
    }
    count
}

fn collect_ffz_sets(val: &Value, out: &mut Vec<(String, EmoteDef)>) -> usize {
    let mut count = 0;
    let Some(sets) = val.get("sets").and_then(|s| s.as_object()) else {
        return 0;
    };
    for set_obj in sets.values() {
        if let Some(emoticons) = set_obj.get("emoticons").and_then(|e| e.as_array()) {
            for em in emoticons {
                let Some(name) = em.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(id) = em.get("id").and_then(|v| v.as_u64()) else {
                    continue;
                };
                out.push((
                    name.to_string(),
                    EmoteDef {
                        name: name.to_string(),
                        provider: "ffz".to_string(),
                        url: format!("https://cdn.frankerfacez.com/emote/{id}/2"),
                    },
                ));
                count += 1;
            }
        }
    }
    count
}

fn flush_text(pending_text: &mut String, tokens: &mut Vec<Value>) {
    if !pending_text.is_empty() {
        let s = std::mem::take(pending_text);
        tokens.push(json!({ "type": "text", "value": s }));
    }
}

fn fetch_json(url: &str) -> Option<Value> {
    let resp = http_request("GET", url, &[("Accept", "application/json")], None, 7000).ok()?;
    if resp.status < 200 || resp.status >= 300 {
        return None;
    }
    serde_json::from_slice(&resp.body).ok()
}

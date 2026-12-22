use crate::skins::SkinManifest;
use crate::ws_hub::WsHub;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEMO_DURATION_MS: u64 = 214_000;

const DEMO_ARTWORK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 320">
  <defs>
    <linearGradient id="sky" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#190833"/>
      <stop offset="55%" stop-color="#531466"/>
      <stop offset="100%" stop-color="#ff2a85"/>
    </linearGradient>
    <linearGradient id="sun" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#ffe66d"/>
      <stop offset="55%" stop-color="#ff7b00"/>
      <stop offset="100%" stop-color="#ff2a85"/>
    </linearGradient>
  </defs>
  <rect width="320" height="320" fill="url(#sky)"/>
  <circle cx="160" cy="148" r="76" fill="url(#sun)"/>
  <rect x="70" y="160" width="180" height="6" fill="#2b0b44"/>
  <rect x="70" y="176" width="180" height="8" fill="#2b0b44"/>
  <rect x="70" y="194" width="180" height="10" fill="#2b0b44"/>
  <rect y="212" width="320" height="108" fill="#100422"/>
  <g stroke="#00f0ff" stroke-width="2" opacity="0.72">
    <line x1="0" y1="224" x2="320" y2="224"/>
    <line x1="0" y1="242" x2="320" y2="242"/>
    <line x1="0" y1="266" x2="320" y2="266"/>
    <line x1="0" y1="296" x2="320" y2="296"/>
    <line x1="160" y1="212" x2="160" y2="320"/>
    <line x1="120" y1="212" x2="40" y2="320"/>
    <line x1="200" y1="212" x2="280" y2="320"/>
    <line x1="80" y1="212" x2="-40" y2="320"/>
    <line x1="240" y1="212" x2="360" y2="320"/>
  </g>
</svg>"##;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub port: u16,
    pub active_skin: String,
    pub preferred_source: String,
    pub ignored_sources: Vec<String>,
    pub hide_when_paused: bool,
    pub hide_when_stopped: bool,
    pub show_artwork: bool,
    pub show_progress: bool,
    pub show_source_badge: bool,
    pub open_dashboard_on_start: bool,
    pub widget_scale: f32,
    pub use_nowbar_widget_in_obs: bool,
    pub viz_style: String,
    pub viz_position: String,
    pub layout_aspect: String,
    pub card_border_effect: String,
    pub cover_effect: String,
    pub track_transition: String,
    pub progress_style: String,
    pub widget_opacity: f32,
    pub show_album: bool,
    pub skin_options: HashMap<String, Value>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            port: 3800,
            active_skin: "retrowave".to_string(),
            preferred_source: "auto".to_string(),
            ignored_sources: Vec::new(),
            hide_when_paused: false,
            hide_when_stopped: true,
            show_artwork: true,
            show_progress: true,
            show_source_badge: true,
            open_dashboard_on_start: true,
            widget_scale: 1.0,
            use_nowbar_widget_in_obs: true,
            viz_style: "auto".to_string(),
            viz_position: "both".to_string(),
            layout_aspect: "horizontal".to_string(),
            card_border_effect: "none".to_string(),
            cover_effect: "none".to_string(),
            track_transition: "fade".to_string(),
            progress_style: "default".to_string(),
            widget_opacity: 1.0,
            show_album: true,
            skin_options: HashMap::new(),
        }
    }
}

impl AppConfig {
    pub fn sanitize(&mut self) {
        if self.port == 0 {
            self.port = 3800;
        }
        if self.active_skin.trim().is_empty() {
            self.active_skin = "retrowave".to_string();
        }
        if self.preferred_source.trim().is_empty() {
            self.preferred_source = "auto".to_string();
        }
        if !self.widget_scale.is_finite() {
            self.widget_scale = 1.0;
        }
        self.widget_scale = self.widget_scale.clamp(0.5, 2.0);
        if !matches!(
            self.viz_style.as_str(),
            "auto"
                | "bars"
                | "dots"
                | "waves"
                | "mirror"
                | "spikes"
                | "pulse-ring"
                | "aurora-ribbon"
                | "pixel-blocks"
                | "spectrum-arc"
                | "off"
        ) {
            self.viz_style = "auto".to_string();
        }
        if !matches!(self.viz_position.as_str(), "both" | "cover" | "card") {
            self.viz_position = "both".to_string();
        }
        if !matches!(
            self.layout_aspect.as_str(),
            "horizontal" | "vertical-2x3" | "vertical-9x16"
        ) {
            self.layout_aspect = "horizontal".to_string();
        }
        if !matches!(
            self.card_border_effect.as_str(),
            "none"
                | "pulse-glow"
                | "rainbow-flow"
                | "conic-sweep"
                | "cyber-shimmer"
                | "neon-flicker"
                | "breathing"
                | "beat-react"
        ) {
            self.card_border_effect = "none".to_string();
        }
        if !matches!(
            self.cover_effect.as_str(),
            "none"
                | "float"
                | "bounce"
                | "beat-pulse"
                | "vinyl-spin"
                | "tilt-3d"
                | "holo-sheen"
                | "neon-ring"
        ) {
            self.cover_effect = "none".to_string();
        }
        if !matches!(
            self.track_transition.as_str(),
            "fade" | "slide-up" | "glitch" | "zoom-pop" | "flip"
        ) {
            self.track_transition = "fade".to_string();
        }
        if !matches!(
            self.progress_style.as_str(),
            "default" | "rainbow" | "striped" | "glow-tip" | "segmented"
        ) {
            self.progress_style = "default".to_string();
        }
        if !self.widget_opacity.is_finite() {
            self.widget_opacity = 1.0;
        }
        self.widget_opacity = self.widget_opacity.clamp(0.4, 1.0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaSessionInfo {
    pub id: String,
    pub display_name: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaState {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub source_app: String,
    pub source_name: String,
    pub status: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub server_time_ms: u64,
    pub artwork_id: String,
    pub has_artwork: bool,
    pub demo: bool,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            album_artist: String::new(),
            source_app: String::new(),
            source_name: String::new(),
            status: "stopped".to_string(),
            position_ms: 0,
            duration_ms: 0,
            server_time_ms: now_unix_ms(),
            artwork_id: String::new(),
            has_artwork: false,
            demo: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ArtworkData {
    pub id: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicStatePayload {
    pub media: MediaState,
    pub config: AppConfig,
    pub active_skin: String,
    pub skins: Vec<SkinManifest>,
    pub sessions: Vec<MediaSessionInfo>,
    pub demo_mode: bool,
    pub server_port: u16,
    pub widget_url: String,
}

#[derive(Debug, Clone, Default)]
pub struct RuntimeStatus {
    pub irc_connected: bool,
    pub eventsub_connected: bool,
    pub obs_connected: bool,
    pub obs_error: String,
    pub obs_current_scene: String,
    pub obs_scenes: Vec<String>,
    pub emotes_loaded: usize,
    pub emote_counts: (usize, usize, usize),
    // Kick
    pub kick_connected: bool,
    pub kick_authenticated: bool,
    pub kick_live: bool,
    pub kick_viewers: u64,
    pub kick_transport: String,
    pub kick_error: String,
    // YouTube
    pub youtube_connected: bool,
    pub youtube_authenticated: bool,
    pub youtube_live: bool,
    pub youtube_viewers: u64,
    pub youtube_mode: String,
    pub youtube_video_id: String,
    pub youtube_broadcast_title: String,
    pub youtube_error: String,
}

struct SharedInner {
    companion: Value,
    music_config: AppConfig,
    media: MediaState,
    sessions: Vec<MediaSessionInfo>,
    artwork: Option<Arc<ArtworkData>>,
    skins: Vec<SkinManifest>,
    recent_chat: Vec<Value>,
    demo_mode: bool,
    demo_started_at: Instant,
    last_ws_music_sig: String,
    last_sse_emit: Instant,
    state_version: u64,
    reload_version: u64,
    status: RuntimeStatus,
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub media_dir: PathBuf,
    pub skins_dir: PathBuf,
    pub ws_hub: Arc<WsHub>,
    bound_port: AtomicU16,
    shutdown: AtomicBool,
    inner: Mutex<SharedInner>,
    notify: Condvar,
}

fn default_image_style() -> Value {
    json!({
        "effect": "none",
        "width": 220,
        "scale": 1,
        "rotation": 0,
        "flipX": false,
        "flipY": false,
        "borderRadius": 12,
        "opacity": 1,
        "brightness": 100,
        "contrast": 100,
        "saturate": 100,
        "blur": 0,
        "hueRotate": 0,
        "sepia": 0,
        "grayscale": 0,
        "neonShadow": true
    })
}

fn default_companion_state(media_dir: &Path) -> Value {
    let media_str = media_dir.to_string_lossy().to_string();
    json!({
        "channel": "comfygamers",
        "channelId": "27358087",
        "latestFollower": "ComfyViewer",
        "latestFollowerByPlatform": { "twitch": "ComfyViewer", "kick": "", "youtube": "" },
        "latestSubscriber": "NeonSub",
        "latestSubscriberByPlatform": { "twitch": "NeonSub", "kick": "", "youtube": "" },
        "latestCheer": { "user": "PixelHero", "bits": 100, "amountDisplay": "100 Bits", "platform": "twitch" },
        "latestRaid": { "user": "RetroRaider", "viewers": 25, "platform": "twitch" },
        "subGoal": { "current": 15, "target": 30, "title": "META DE SUBS" },
        "followGoal": { "current": 240, "target": 300, "title": "META DE SEGUIDORES" },
        "nowPlaying": {
            "title": "Synthwave Dreams - Night Drive",
            "artist": "ComfyGamers Radio",
            "source": "Windows SMTC",
            "isPlaying": false,
            "artworkUrl": "",
            "positionMs": 0,
            "durationMs": 0
        },
        "mediaConfig": {
            "activeFolder": media_str,
            "customFolders": [media_str],
            "allowedFiles": []
        },
        "alertsConfig": {
            "durationMs": 6500,
            "soundEnabled": true,
            "ttsEnabled": true,
            "ttsMinBits": 100,
            "volume": 0.85,
            "paused": false,
            "showPlatformBadge": true
        },
        "alertProfiles": {
            "follow": {
                "enabled": true,
                "badgeText": "NUEVO SEGUIDOR",
                "subtitleTemplate": "¡{user} se sumó a la familia ComfyGamers!",
                "accentColor": "#ff2a85",
                "layout": "card",
                "animationIn": "bounce",
                "animationOut": "fade-down",
                "mediaUrl": "",
                "soundUrl": "",
                "synthPreset": "follow",
                "durationMs": 6000,
                "volume": 0.85,
                "ttsEnabled": false,
                "imageStyle": default_image_style()
            },
            "sub": {
                "enabled": true,
                "badgeText": "NUEVO SUSCRIPTOR",
                "subtitleTemplate": "¡{user} activó su suscripción ({tier})!",
                "accentColor": "#ffb800",
                "layout": "card",
                "animationIn": "zoom-glitch",
                "animationOut": "fade-down",
                "mediaUrl": "",
                "soundUrl": "",
                "synthPreset": "sub",
                "durationMs": 7000,
                "volume": 0.9,
                "ttsEnabled": true,
                "imageStyle": default_image_style()
            },
            "resub": {
                "enabled": true,
                "badgeText": "RESUSCRIPCIÓN",
                "subtitleTemplate": "¡{user} cumple {months} meses bancando ({tier})!",
                "accentColor": "#00f0ff",
                "layout": "card",
                "animationIn": "cyber-flip",
                "animationOut": "fade-down",
                "mediaUrl": "",
                "soundUrl": "",
                "synthPreset": "resub",
                "durationMs": 7500,
                "volume": 0.9,
                "ttsEnabled": true,
                "imageStyle": default_image_style()
            },
            "giftsub": {
                "enabled": true,
                "badgeText": "SUBS REGALADAS",
                "subtitleTemplate": "¡{user} regaló {count} suscripción(es) a la comunidad!",
                "accentColor": "#b829ff",
                "layout": "card",
                "animationIn": "bounce",
                "animationOut": "fade-down",
                "mediaUrl": "",
                "soundUrl": "",
                "synthPreset": "giftsub",
                "durationMs": 7500,
                "volume": 0.9,
                "ttsEnabled": false,
                "imageStyle": default_image_style()
            },
            "cheer": {
                "enabled": true,
                "badgeText": "BITS ENVIADOS",
                "subtitleTemplate": "¡{user} lanzó {bits} Bits en el stream!",
                "accentColor": "#00f0ff",
                "layout": "card",
                "animationIn": "zoom-glitch",
                "animationOut": "fade-down",
                "mediaUrl": "",
                "soundUrl": "",
                "synthPreset": "cheer",
                "durationMs": 7000,
                "volume": 0.9,
                "ttsEnabled": true,
                "imageStyle": default_image_style()
            },
            "raid": {
                "enabled": true,
                "badgeText": "ALERTA DE RAID",
                "subtitleTemplate": "¡{user} cayó con una Raid de {viewers} espectadores!",
                "accentColor": "#ff5500",
                "layout": "card",
                "animationIn": "slide-down",
                "animationOut": "fade-down",
                "mediaUrl": "",
                "soundUrl": "",
                "synthPreset": "raid",
                "durationMs": 8000,
                "volume": 0.95,
                "ttsEnabled": false,
                "imageStyle": default_image_style()
            },
            "redemption": {
                "enabled": true,
                "badgeText": "CANJE DEL CANAL",
                "subtitleTemplate": "¡{user} canjeó: {reward}!",
                "accentColor": "#a855f7",
                "layout": "card",
                "animationIn": "fade-neon",
                "animationOut": "fade-down",
                "mediaUrl": "",
                "soundUrl": "",
                "synthPreset": "redemption",
                "durationMs": 6500,
                "volume": 0.85,
                "ttsEnabled": true,
                "imageStyle": default_image_style()
            }
        },
        "overlayConfig": {
            "fontFamily": "Orbitron",
            "chatFontSize": 15,
            "chatBgOpacity": 0.88,
            "chatAccentColor": "#ff2a85",
            "followPillColor": "#ffffff",
            "followPillGlow": "#ff2a85",
            "subPillColor": "#fff8dc",
            "subPillGlow": "#ffb800",
            "customFrameMediaUrl": "",
            "customFrameOpacity": 1.0,
            "customCss": ""
        },
        "soundboard": {
            "enabled": true,
            "chatTriggersEnabled": true,
            "globalCooldownSec": 3,
            "playInAlertsWidget": true,
            "items": [
                {
                    "id": "sb-gg",
                    "name": "GG Épico",
                    "command": "!gg",
                    "icon": "🏆",
                    "color": "#ffb800",
                    "soundUrl": "",
                    "mediaUrl": "",
                    "synthEffect": "victory",
                    "volume": 0.85,
                    "cooldownSec": 10,
                    "permission": "everyone",
                    "durationMs": 4000,
                    "showOnScreen": true
                },
                {
                    "id": "sb-hype",
                    "name": "Sirena Synth Hype",
                    "command": "!hype",
                    "icon": "🚀",
                    "color": "#ff2a85",
                    "soundUrl": "",
                    "mediaUrl": "",
                    "synthEffect": "laser-hype",
                    "volume": 0.85,
                    "cooldownSec": 12,
                    "permission": "everyone",
                    "durationMs": 4500,
                    "showOnScreen": true
                },
                {
                    "id": "sb-fail",
                    "name": "Fail / F en el Chat",
                    "command": "!f",
                    "icon": "💀",
                    "color": "#a855f7",
                    "soundUrl": "",
                    "mediaUrl": "",
                    "synthEffect": "sad-trombone",
                    "volume": 0.85,
                    "cooldownSec": 10,
                    "permission": "everyone",
                    "durationMs": 4000,
                    "showOnScreen": true
                },
                {
                    "id": "sb-susto",
                    "name": "Alerta / Susto",
                    "command": "!susto",
                    "icon": "👻",
                    "color": "#00f0ff",
                    "soundUrl": "",
                    "mediaUrl": "",
                    "synthEffect": "jumpscare",
                    "volume": 0.95,
                    "cooldownSec": 20,
                    "permission": "subs",
                    "durationMs": 3500,
                    "showOnScreen": true
                },
                {
                    "id": "sb-levelup",
                    "name": "Power Up Retro",
                    "command": "!power",
                    "icon": "⚡",
                    "color": "#10b981",
                    "soundUrl": "",
                    "mediaUrl": "",
                    "synthEffect": "powerup",
                    "volume": 0.85,
                    "cooldownSec": 8,
                    "permission": "everyone",
                    "durationMs": 3500,
                    "showOnScreen": true
                }
            ]
        },
        "chatConfig": {
            "hideMessagesAfterSec": 0,
            "showBadges": true,
            "showPlatformBadge": true,
            "show7TV": true,
            "showBTTV": true,
            "showFFZ": true,
            "ignoreBots": false,
            "ignoredUsers": ["streamelements", "nightbot", "moobot", "kickbot", "botrix"]
        },
        "comboConfig": {
            "minCombo": 2,
            "windowMs": 12000,
            "spawnParticles": true
        },
        "theme": {
            "violet": "#a855f7",
            "neonViolet": "#d946ef",
            "magenta": "#ff2a85",
            "sunsetGold": "#ffb800",
            "sunsetOrange": "#ff6b00",
            "cyan": "#00f0ff",
            "bgDark": "rgba(16, 8, 38, 0.82)"
        },
        "twitchConfig": {
            "enabled": true
        },
        "twitchAuth": {
            "clientId": "",
            "accessToken": "",
            "userId": "27358087",
            "login": "comfygamers"
        },
        "kickConfig": {
            "enabled": false,
            "channel": "",
            "channelId": "",
            "chatroomId": "",
            "broadcasterUserId": "",
            "pusherKey": "",
            "pusherCluster": "us2"
        },
        "kickAuth": {
            "clientId": "",
            "clientSecret": "",
            "accessToken": "",
            "refreshToken": "",
            "expiresAtMs": 0,
            "userId": "",
            "username": "",
            "slug": "",
            "authMode": "",
            "authBrokerUrl": "",
            "scopes": []
        },
        "youtubeConfig": {
            "enabled": false,
            "channelHandle": "",
            "channelId": "",
            "videoId": "",
            "liveChatId": "",
            "mode": "auto"
        },
        "youtubeAuth": {
            "apiKey": "",
            "clientId": "",
            "clientSecret": "",
            "accessToken": "",
            "refreshToken": "",
            "expiresAtMs": 0,
            "channelId": "",
            "channelTitle": "",
            "scopes": []
        },
        "obsConfig": {
            "host": "127.0.0.1",
            "port": 4455,
            "password": ""
        },
        "obsSourceBackups": {},
        "community": crate::community::default_community_config(),
        "streamPresets": [],
        "eventHistory": []
    })
}

pub fn deep_merge_json(target: &mut Value, source: &Value) {
    if let (Some(t_obj), Some(s_obj)) = (target.as_object_mut(), source.as_object()) {
        for (k, v) in s_obj {
            if v.is_object() {
                if let Some(existing) = t_obj.get_mut(k) {
                    if existing.is_object() {
                        deep_merge_json(existing, v);
                        continue;
                    }
                }
            }
            t_obj.insert(k.clone(), v.clone());
        }
    }
}

fn save_state_file(data_dir: &Path, companion: &Value, music_cfg: &AppConfig) {
    let _ = fs::create_dir_all(data_dir);
    let mut to_save = companion.clone();
    if let Some(obj) = to_save.as_object_mut() {
        if let Ok(mc_val) = serde_json::to_value(music_cfg) {
            obj.insert("musicConfig".to_string(), mc_val);
        }
    }
    let path = data_dir.join("state.json");
    let tmp = data_dir.join("state.json.tmp");
    if let Ok(json_str) = serde_json::to_string_pretty(&to_save) {
        if fs::write(&tmp, json_str).is_ok() {
            if path.exists() {
                let _ = fs::remove_file(&path);
            }
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn load_initial_state(data_dir: &Path, media_dir: &Path) -> (Value, AppConfig) {
    let _ = fs::create_dir_all(data_dir);
    let _ = fs::create_dir_all(media_dir);
    let mut companion = default_companion_state(media_dir);
    let state_path = data_dir.join("state.json");

    if let Ok(raw) = fs::read_to_string(&state_path) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            deep_merge_json(&mut companion, &parsed);
        }
    }

    let mut music_cfg = if let Some(mc) = companion.get("musicConfig") {
        serde_json::from_value::<AppConfig>(mc.clone()).unwrap_or_default()
    } else {
        // Optional one-time import from standalone NowBar portable config if present
        let nowbar_cfg_path = Path::new(r"C:\Users\José\.gemini\antigravity\scratch\nowbar\dist\NowBar-Portable\config.json");
        if let Ok(nb_raw) = fs::read_to_string(nowbar_cfg_path) {
            let mut imported = serde_json::from_str::<AppConfig>(&nb_raw).unwrap_or_default();
            imported.port = 3800;
            imported
        } else {
            AppConfig::default()
        }
    };
    music_cfg.sanitize();
    save_state_file(data_dir, &companion, &music_cfg);
    (companion, music_cfg)
}

impl AppState {
    pub fn load(_portable_dir: PathBuf, skins_dir: PathBuf, skins: Vec<SkinManifest>, ws_hub: Arc<WsHub>) -> Self {
        let data_dir = _portable_dir.join("data");
        let media_dir = _portable_dir.join("media");
        let (companion, mut music_config) = load_initial_state(&data_dir, &media_dir);
        let port = music_config.port;

        if !skins.is_empty() && !skins.iter().any(|s| s.id == music_config.active_skin) {
            music_config.active_skin = skins[0].id.clone();
            save_state_file(&data_dir, &companion, &music_config);
        }

        Self {
            data_dir,
            media_dir,
            skins_dir,
            ws_hub,
            bound_port: AtomicU16::new(port),
            shutdown: AtomicBool::new(false),
            inner: Mutex::new(SharedInner {
                companion,
                music_config,
                media: MediaState::default(),
                sessions: Vec::new(),
                artwork: None,
                skins,
                recent_chat: Vec::new(),
                demo_mode: false,
                demo_started_at: Instant::now(),
                last_ws_music_sig: String::new(),
                last_sse_emit: Instant::now(),
                state_version: 1,
                reload_version: 1,
                status: RuntimeStatus::default(),
            }),
            notify: Condvar::new(),
        }
    }

    pub fn set_bound_port(&self, port: u16) {
        self.bound_port.store(port, Ordering::Relaxed);
    }

    pub fn bound_port(&self) -> u16 {
        self.bound_port.load(Ordering::Relaxed)
    }

    pub fn widget_url(&self) -> String {
        format!("http://127.0.0.1:{}/widget", self.bound_port())
    }

    pub fn dashboard_url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.bound_port())
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(mut g) = self.inner.lock() {
            g.state_version = g.state_version.wrapping_add(1);
            self.notify.notify_all();
        }
    }

    // ==================== NOWBAR COMPATIBLE METHODS ====================
    pub fn config_snapshot(&self) -> AppConfig {
        self.inner.lock().map(|g| g.music_config.clone()).unwrap_or_default()
    }

    pub fn update_config<F>(&self, updater: F) -> Result<AppConfig, String>
    where
        F: FnOnce(&mut AppConfig, &[SkinManifest]),
    {
        let (cfg, nb_json) = {
            let mut g = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let skins = g.skins.clone();
            updater(&mut g.music_config, &skins);
            g.music_config.sanitize();
            save_state_file(&self.data_dir, &g.companion, &g.music_config);
            g.state_version = g.state_version.wrapping_add(1);
            let cfg = g.music_config.clone();
            self.notify.notify_all();
            let nb_val = serde_json::to_value(build_public_payload(&g, self.bound_port())).unwrap_or(Value::Null);
            (cfg, nb_val)
        };
        self.ws_hub.broadcast("nowbar:update", nb_json);
        Ok(cfg)
    }

    pub fn set_active_skin(&self, skin_id: &str) -> Result<AppConfig, String> {
        let target = skin_id.to_string();
        self.update_config(|cfg, skins| {
            if skins.iter().any(|s| s.id == target) {
                cfg.active_skin = target;
            }
        })
    }

    pub fn set_skins(&self, skins: Vec<SkinManifest>, trigger_reload: bool) {
        let nb_json = {
            let Ok(mut g) = self.inner.lock() else { return; };
            let active_exists = skins.iter().any(|s| s.id == g.music_config.active_skin);
            if !active_exists {
                g.music_config.active_skin = skins
                    .first()
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| "retrowave".to_string());
                save_state_file(&self.data_dir, &g.companion, &g.music_config);
            }
            g.skins = skins;
            g.state_version = g.state_version.wrapping_add(1);
            if trigger_reload {
                g.reload_version = g.reload_version.wrapping_add(1);
            }
            self.notify.notify_all();
            serde_json::to_value(build_public_payload(&g, self.bound_port())).unwrap_or(Value::Null)
        };
        self.ws_hub.broadcast("nowbar:update", nb_json);
    }

    pub fn skins_snapshot(&self) -> Vec<SkinManifest> {
        self.inner.lock().map(|g| g.skins.clone()).unwrap_or_default()
    }

    pub fn set_demo_mode(&self, enabled: bool) {
        let (nb_json, np_json) = {
            let Ok(mut g) = self.inner.lock() else { return; };
            g.demo_mode = enabled;
            if enabled {
                g.demo_started_at = Instant::now();
            }
            g.state_version = g.state_version.wrapping_add(1);
            self.notify.notify_all();
            let payload = build_public_payload(&g, self.bound_port());
            let np = json!({
                "title": payload.media.title,
                "artist": payload.media.artist,
                "source": payload.media.source_name,
                "isPlaying": payload.media.status == "playing",
                "artworkUrl": if payload.media.has_artwork { format!("/api/artwork?id={}", payload.media.artwork_id) } else { String::new() },
                "positionMs": payload.media.position_ms,
                "durationMs": payload.media.duration_ms
            });
            (serde_json::to_value(&payload).unwrap_or(Value::Null), np)
        };
        self.ws_hub.broadcast("music:update", np_json);
        self.ws_hub.broadcast("nowbar:update", nb_json);
    }

    pub fn update_media(
        &self,
        new_media: MediaState,
        new_sessions: Vec<MediaSessionInfo>,
        new_artwork: Option<Arc<ArtworkData>>,
        artwork_changed: bool,
    ) {
        let mut ws_music_to_send: Option<Value> = None;
        let mut ws_nowbar_to_send: Option<Value> = None;

        if let Ok(mut g) = self.inner.lock() {
            let meta_changed = g.media.title != new_media.title
                || g.media.artist != new_media.artist
                || g.media.album != new_media.album
                || g.media.album_artist != new_media.album_artist
                || g.media.source_app != new_media.source_app
                || g.media.source_name != new_media.source_name
                || g.media.status != new_media.status
                || g.media.duration_ms != new_media.duration_ms
                || g.media.artwork_id != new_media.artwork_id
                || g.media.has_artwork != new_media.has_artwork
                || g.media.demo != new_media.demo
                || g.sessions != new_sessions
                || artwork_changed;

            let expected_pos = if g.media.status == "playing" {
                g.media
                    .position_ms
                    .saturating_add(g.last_sse_emit.elapsed().as_millis() as u64)
            } else {
                g.media.position_ms
            };
            let pos_jumped = new_media.status == "playing"
                && ((new_media.position_ms as i64 - expected_pos as i64).abs() > 1500
                    || g.last_sse_emit.elapsed() >= Duration::from_secs(5));

            let changed = meta_changed || pos_jumped;

            if changed {
                g.media = new_media.clone();
                g.last_sse_emit = Instant::now();
            } else {
                g.media.position_ms = new_media.position_ms;
                g.media.server_time_ms = new_media.server_time_ms;
            }
            g.sessions = new_sessions;
            if artwork_changed {
                g.artwork = new_artwork;
            }

            let sig = format!(
                "{}|{}|{}|{}|{}|{}",
                new_media.title,
                new_media.artist,
                new_media.source_name,
                new_media.status,
                new_media.artwork_id,
                g.demo_mode
            );

            if sig != g.last_ws_music_sig {
                g.last_ws_music_sig = sig;
                if !g.demo_mode && !new_media.title.is_empty() {
                    let artwork_url = if new_media.has_artwork {
                        format!("/api/artwork?v={}", new_media.artwork_id)
                    } else {
                        String::new()
                    };
                    let np = json!({
                        "title": new_media.title,
                        "artist": if !new_media.artist.is_empty() {
                            new_media.artist.clone()
                        } else if !new_media.album_artist.is_empty() {
                            new_media.album_artist.clone()
                        } else {
                            new_media.source_name.clone()
                        },
                        "source": new_media.source_name,
                        "isPlaying": new_media.status == "playing",
                        "artworkUrl": artwork_url,
                        "positionMs": new_media.position_ms,
                        "durationMs": new_media.duration_ms
                    });
                    if let Some(obj) = g.companion.as_object_mut() {
                        obj.insert("nowPlaying".to_string(), np.clone());
                    }
                    ws_music_to_send = Some(np);
                } else if !g.demo_mode && new_media.status == "stopped" {
                    if let Some(np_obj) = g.companion.get_mut("nowPlaying").and_then(|v| v.as_object_mut()) {
                        np_obj.insert("isPlaying".to_string(), Value::Bool(false));
                        ws_music_to_send = Some(Value::Object(np_obj.clone()));
                    }
                }
                ws_nowbar_to_send = Some(
                    serde_json::to_value(build_public_payload(&g, self.bound_port())).unwrap_or(Value::Null),
                );
            }

            if changed {
                g.state_version = g.state_version.wrapping_add(1);
                self.notify.notify_all();
            }
        }

        if let Some(np) = ws_music_to_send {
            self.ws_hub.broadcast("music:update", np);
        }
        if let Some(nb) = ws_nowbar_to_send {
            self.ws_hub.broadcast("nowbar:update", nb);
        }
    }

    pub fn current_artwork(&self) -> Option<Arc<ArtworkData>> {
        let g = self.inner.lock().ok()?;
        if g.demo_mode {
            return Some(Arc::new(ArtworkData {
                id: "demo".to_string(),
                mime: "image/svg+xml".to_string(),
                bytes: DEMO_ARTWORK_SVG.to_vec(),
            }));
        }
        g.artwork.clone()
    }

    pub fn public_payload(&self) -> PublicStatePayload {
        let port = self.bound_port();
        let g = self.inner.lock().expect("AppState mutex poisoned");
        build_public_payload(&g, port)
    }

    pub fn versions(&self) -> (u64, u64) {
        self.inner
            .lock()
            .map(|g| (g.state_version, g.reload_version))
            .unwrap_or((0, 0))
    }

    pub fn wait_for_change(
        &self,
        last_state_v: u64,
        last_reload_v: u64,
        timeout: Duration,
    ) -> (bool, bool, bool, u64, u64) {
        let mut g = match self.inner.lock() {
            Ok(guard) => guard,
            Err(_) => return (false, false, true, last_state_v, last_reload_v),
        };

        if self.is_shutdown() {
            return (false, false, true, g.state_version, g.reload_version);
        }

        if g.state_version == last_state_v && g.reload_version == last_reload_v {
            let (guard, _) = self
                .notify
                .wait_timeout_while(g, timeout, |st| {
                    !self.shutdown.load(Ordering::Acquire)
                        && st.state_version == last_state_v
                        && st.reload_version == last_reload_v
                })
                .unwrap_or_else(|e| e.into_inner());
            g = guard;
        }

        (
            g.state_version != last_state_v,
            g.reload_version != last_reload_v,
            self.is_shutdown(),
            g.state_version,
            g.reload_version,
        )
    }

    pub fn is_eventsub_connected(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.status.eventsub_connected)
            .unwrap_or(false)
    }

    pub fn soundboard_snapshot(&self) -> Value {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.companion.get("soundboard").cloned())
            .unwrap_or_else(|| json!({}))
    }

    pub fn combo_config(&self) -> (u64, usize) {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.companion.get("comboConfig").cloned())
            .map(|cfg| {
                let win = cfg.get("windowMs").and_then(|v| v.as_u64()).unwrap_or(12_000);
                let min = cfg.get("minCombo").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
                (win, min)
            })
            .unwrap_or((12_000, 2))
    }

    pub fn delete_recent_chat_by_id(&self, msg_id: &str) {
        if msg_id.is_empty() {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            g.recent_chat.retain(|m| {
                m.get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s != msg_id)
                    .unwrap_or(true)
            });
        }
    }

    // ==================== COMPANION STATE METHODS ====================
    pub fn companion_snapshot(&self) -> Value {
        self.inner.lock().map(|g| g.companion.clone()).unwrap_or(Value::Null)
    }

    pub fn twitch_enabled(&self) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|g| {
                g.companion
                    .get("twitchConfig")
                    .and_then(|c| c.get("enabled"))
                    .and_then(|v| v.as_bool())
            })
            .unwrap_or(true)
    }

    pub fn sanitized_companion_state(&self) -> Value {
        let mut st = self.companion_snapshot();
        if let Some(auth) = st.get_mut("twitchAuth").and_then(|v| v.as_object_mut()) {
            let has = auth
                .get("accessToken")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            if has {
                auth.insert("hasToken".to_string(), Value::Bool(true));
                auth.insert(
                    "accessToken".to_string(),
                    Value::String("***configured***".to_string()),
                );
            }
        }
        if let Some(auth) = st.get_mut("kickAuth").and_then(|v| v.as_object_mut()) {
            mask_secret_field(auth, "accessToken", "hasToken");
            mask_secret_field(auth, "refreshToken", "hasRefreshToken");
            mask_secret_field(auth, "clientSecret", "hasClientSecret");
        }
        if let Some(auth) = st.get_mut("youtubeAuth").and_then(|v| v.as_object_mut()) {
            mask_secret_field(auth, "accessToken", "hasToken");
            mask_secret_field(auth, "refreshToken", "hasRefreshToken");
            mask_secret_field(auth, "clientSecret", "hasClientSecret");
            mask_secret_field(auth, "apiKey", "hasApiKey");
        }
        if let Some(obs) = st.get_mut("obsConfig").and_then(|v| v.as_object_mut()) {
            let has_pw = obs
                .get("password")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            obs.insert("hasPassword".to_string(), Value::Bool(has_pw));
            if has_pw {
                obs.insert(
                    "password".to_string(),
                    Value::String("***configured***".to_string()),
                );
            }
        }
        st
    }

    pub fn push_chat_message(&self, msg: Value) {
        if let Ok(mut g) = self.inner.lock() {
            let new_id = msg.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if !new_id.is_empty() {
                if g.recent_chat
                    .last()
                    .and_then(|m| m.get("id"))
                    .and_then(|v| v.as_str())
                    == Some(new_id)
                {
                    return;
                }
            }
            g.recent_chat.push(msg);
            if g.recent_chat.len() > 30 {
                let drop_n = g.recent_chat.len() - 30;
                g.recent_chat.drain(0..drop_n);
            }
        }
    }

    pub fn recent_chat_snapshot(&self) -> Vec<Value> {
        self.inner
            .lock()
            .map(|g| g.recent_chat.clone())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn clear_recent_chat(&self, username: Option<&str>) {
        self.clear_recent_chat_scoped(None, username);
    }

    pub fn clear_recent_chat_scoped(&self, platform: Option<&str>, username: Option<&str>) {
        let plat_filter = platform
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty() && p != "all");
        let user_filter = username
            .map(|u| u.trim().to_ascii_lowercase())
            .filter(|u| !u.is_empty());

        if let Ok(mut g) = self.inner.lock() {
            match (plat_filter, user_filter) {
                (None, None) => g.recent_chat.clear(),
                (pf, uf) => {
                    g.recent_chat.retain(|m| {
                        let m_plat = m
                            .get("platform")
                            .and_then(|v| v.as_str())
                            .unwrap_or("twitch")
                            .to_ascii_lowercase();
                        let plat_match = pf.as_ref().map(|p| p == &m_plat).unwrap_or(true);
                        let m_user = m
                            .get("username")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        let user_match = uf.as_ref().map(|u| u == &m_user).unwrap_or(true);
                        !(plat_match && user_match)
                    });
                }
            }
        }
    }

    pub fn update_companion(&self, patch: &Value) -> Value {
        let sanitized = {
            let Ok(mut g) = self.inner.lock() else { return Value::Null; };
            deep_merge_json(&mut g.companion, patch);
            save_state_file(&self.data_dir, &g.companion, &g.music_config);
            g.state_version = g.state_version.wrapping_add(1);
            self.notify.notify_all();
            drop(g);
            self.sanitized_companion_state()
        };
        sanitized
    }

    pub fn set_companion_field(&self, key: &str, value: Value) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(obj) = g.companion.as_object_mut() {
                obj.insert(key.to_string(), value);
                save_state_file(&self.data_dir, &g.companion, &g.music_config);
            }
        }
    }

    pub fn status_snapshot(&self) -> Value {
        let g = self.inner.lock().unwrap();
        let twitch_enabled = g
            .companion
            .get("twitchConfig")
            .and_then(|v| v.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let channel = g
            .companion
            .get("channel")
            .and_then(|v| v.as_str())
            .unwrap_or("comfygamers")
            .to_string();
        let has_token = g
            .companion
            .get("twitchAuth")
            .and_then(|v| v.get("accessToken"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        let login = g
            .companion
            .get("twitchAuth")
            .and_then(|v| v.get("login"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&channel)
            .to_string();

        let kick_cfg = g.companion.get("kickConfig");
        let kick_auth = g.companion.get("kickAuth");
        let kick_enabled = kick_cfg
            .and_then(|c| c.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let kick_channel = kick_cfg
            .and_then(|c| c.get("channel"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let kick_slug = kick_auth
            .and_then(|a| a.get("slug"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&kick_channel)
            .to_string();
        let kick_username = kick_auth
            .and_then(|a| a.get("username"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let kick_has_token = kick_auth
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        let kick_auth_mode = kick_auth
            .and_then(|a| a.get("authMode"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let saved_kick_broker = kick_auth
            .and_then(|a| a.get("authBrokerUrl"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .trim_end_matches('/');
        let builtin_kick_broker = crate::kick_client::default_kick_broker_url();
        let effective_kick_broker = if !saved_kick_broker.is_empty() {
            saved_kick_broker.to_string()
        } else {
            builtin_kick_broker.to_string()
        };
        let has_builtin_kick_broker = !builtin_kick_broker.is_empty();

        let yt_cfg = g.companion.get("youtubeConfig");
        let yt_auth = g.companion.get("youtubeAuth");
        let yt_enabled = yt_cfg
            .and_then(|c| c.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let yt_handle = yt_cfg
            .and_then(|c| c.get("channelHandle"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let yt_channel_title = yt_auth
            .and_then(|a| a.get("channelTitle"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let yt_has_token = yt_auth
            .and_then(|a| a.get("accessToken"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        let yt_has_api_key = yt_auth
            .and_then(|a| a.get("apiKey"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);

        json!({
            "twitchEnabled": twitch_enabled,
            "ircConnected": g.status.irc_connected,
            "channel": channel,
            "eventSubConnected": g.status.eventsub_connected,
            "hasToken": has_token,
            "login": login,
            "obsConnected": g.status.obs_connected,
            "obsError": g.status.obs_error,
            "currentScene": g.status.obs_current_scene,
            "scenes": g.status.obs_scenes,
            "emotesLoaded": g.status.emotes_loaded,
            "emoteCounts": {
                "7tv": g.status.emote_counts.0,
                "bttv": g.status.emote_counts.1,
                "ffz": g.status.emote_counts.2
            },
            "kick": {
                "enabled": kick_enabled,
                "connected": g.status.kick_connected,
                "authenticated": g.status.kick_authenticated,
                "hasToken": kick_has_token,
                "authMode": kick_auth_mode,
                "brokerUrl": effective_kick_broker,
                "hasBuiltInBroker": has_builtin_kick_broker,
                "channel": kick_channel,
                "slug": kick_slug,
                "username": kick_username,
                "live": g.status.kick_live,
                "viewers": g.status.kick_viewers,
                "transport": g.status.kick_transport,
                "error": g.status.kick_error
            },
            "youtube": {
                "enabled": yt_enabled,
                "connected": g.status.youtube_connected,
                "authenticated": g.status.youtube_authenticated,
                "hasToken": yt_has_token,
                "hasApiKey": yt_has_api_key,
                "channelHandle": yt_handle,
                "channelTitle": yt_channel_title,
                "videoId": g.status.youtube_video_id,
                "broadcastTitle": g.status.youtube_broadcast_title,
                "live": g.status.youtube_live,
                "viewers": g.status.youtube_viewers,
                "mode": g.status.youtube_mode,
                "error": g.status.youtube_error
            },
            "nowbarConnected": true,
            "nowbarPort": self.bound_port()
        })
    }

    pub fn update_runtime_status<F>(&self, f: F)
    where
        F: FnOnce(&mut RuntimeStatus),
    {
        if let Ok(mut g) = self.inner.lock() {
            f(&mut g.status);
        }
        let st = self.status_snapshot();
        self.ws_hub.broadcast("status:update", st);
    }

    pub fn labels_payload(&self) -> Value {
        let g = self.inner.lock().unwrap();
        build_labels_payload(&g.companion)
    }

    pub fn dispatch_alert(&self, event_data: Value, update_state: bool) -> Value {
        let (entry, profile, alerts_cfg, labels, history) = {
            let mut g = self.inner.lock().unwrap();
            let mut entry_obj = event_data.as_object().cloned().unwrap_or_else(Map::new);
            if !entry_obj.contains_key("id") {
                let prefix = if update_state { "evt" } else { "replay" };
                entry_obj.insert(
                    "id".to_string(),
                    Value::String(format!("{prefix}-{}", now_unix_ms())),
                );
            }
            if !entry_obj.contains_key("timestamp") {
                entry_obj.insert("timestamp".to_string(), Value::String(iso_now()));
            }
            let platform = normalize_platform(
                entry_obj
                    .get("platform")
                    .and_then(|v| v.as_str())
                    .unwrap_or("twitch"),
            )
            .to_string();
            entry_obj.insert("platform".to_string(), Value::String(platform.clone()));
            let entry = Value::Object(entry_obj);

            if update_state {
                let ev_type = entry
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("follow")
                    .to_string();
                let ev_user = entry
                    .get("user")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                if let Some(comp) = g.companion.as_object_mut() {
                    let hist = comp
                        .entry("eventHistory")
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Some(arr) = hist.as_array_mut() {
                        arr.insert(0, entry.clone());
                        if arr.len() > 60 {
                            arr.truncate(60);
                        }
                    }

                    if !ev_user.is_empty() {
                        match ev_type.as_str() {
                            "follow" => {
                                comp.insert("latestFollower".to_string(), Value::String(ev_user.clone()));
                                let by_plat = comp
                                    .entry("latestFollowerByPlatform")
                                    .or_insert_with(|| json!({ "twitch": "", "kick": "", "youtube": "" }));
                                if let Some(m) = by_plat.as_object_mut() {
                                    m.insert(platform.clone(), Value::String(ev_user));
                                }
                                if let Some(fg) = comp.get_mut("followGoal").and_then(|v| v.as_object_mut()) {
                                    let cur = fg.get("current").and_then(|v| v.as_i64()).unwrap_or(0);
                                    fg.insert("current".to_string(), Value::from(cur + 1));
                                }
                            }
                            "sub" | "resub" | "giftsub" => {
                                comp.insert("latestSubscriber".to_string(), Value::String(ev_user.clone()));
                                let by_plat = comp
                                    .entry("latestSubscriberByPlatform")
                                    .or_insert_with(|| json!({ "twitch": "", "kick": "", "youtube": "" }));
                                if let Some(m) = by_plat.as_object_mut() {
                                    m.insert(platform.clone(), Value::String(ev_user));
                                }
                                let count = entry.get("count").and_then(|v| v.as_i64()).unwrap_or(1);
                                if let Some(sg) = comp.get_mut("subGoal").and_then(|v| v.as_object_mut()) {
                                    let cur = sg.get("current").and_then(|v| v.as_i64()).unwrap_or(0);
                                    sg.insert("current".to_string(), Value::from(cur + count));
                                }
                            }
                            "cheer" => {
                                let bits = entry.get("bits").and_then(|v| v.as_i64()).unwrap_or(100);
                                let amount_display = entry
                                    .get("amountDisplay")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| format!("{bits} Bits"));
                                comp.insert(
                                    "latestCheer".to_string(),
                                    json!({
                                        "user": ev_user,
                                        "bits": bits,
                                        "amountDisplay": amount_display,
                                        "platform": platform
                                    }),
                                );
                            }
                            "raid" => {
                                let viewers = entry.get("viewers").and_then(|v| v.as_i64()).unwrap_or(1);
                                comp.insert(
                                    "latestRaid".to_string(),
                                    json!({
                                        "user": ev_user,
                                        "viewers": viewers,
                                        "platform": platform
                                    }),
                                );
                            }
                            _ => {}
                        }
                    }
                }
                save_state_file(&self.data_dir, &g.companion, &g.music_config);
            }

            let type_key = entry
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("follow")
                .to_ascii_lowercase();
            let profile = g
                .companion
                .get("alertProfiles")
                .and_then(|p| p.get(&type_key))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let alerts_cfg = g
                .companion
                .get("alertsConfig")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let labels = build_labels_payload(&g.companion);
            let history = g
                .companion
                .get("eventHistory")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));

            (entry, profile, alerts_cfg, labels, history)
        };

        self.ws_hub.broadcast("label:update", labels);

        let paused = alerts_cfg
            .get("paused")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let enabled = profile
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        if !paused && enabled {
            let mut trigger_payload = entry.as_object().cloned().unwrap_or_else(Map::new);
            trigger_payload.insert("profile".to_string(), profile);
            trigger_payload.insert("config".to_string(), alerts_cfg);
            self.ws_hub
                .broadcast("alert:trigger", Value::Object(trigger_payload));
        }

        self.ws_hub
            .broadcast("history:update", json!({ "eventHistory": history }));

        entry
    }

    pub fn dispatch_soundboard(&self, item: &Value, triggered_by: &str, source: &str) -> Value {
        let play_in_alerts = self
            .inner
            .lock()
            .ok()
            .and_then(|g| {
                g.companion
                    .get("soundboard")
                    .and_then(|s| s.get("playInAlertsWidget"))
                    .and_then(|v| v.as_bool())
            })
            .unwrap_or(true);

        let mut map = item.as_object().cloned().unwrap_or_else(Map::new);
        map.insert(
            "triggeredBy".to_string(),
            Value::String(triggered_by.to_string()),
        );
        map.insert("source".to_string(), Value::String(source.to_string()));
        map.insert(
            "playInAlertsWidget".to_string(),
            Value::Bool(play_in_alerts),
        );
        map.insert("timestamp".to_string(), Value::from(now_unix_ms()));
        let payload = Value::Object(map);
        self.ws_hub.broadcast("soundboard:trigger", payload.clone());
        payload
    }
}

fn build_public_payload(g: &SharedInner, port: u16) -> PublicStatePayload {
    let widget_url = format!("http://127.0.0.1:{port}/widget");
    let media = if g.demo_mode {
        let elapsed_ms = g.demo_started_at.elapsed().as_millis() as u64;
        MediaState {
            title: "Midnight Outrun (Synthwave Mix)".to_string(),
            artist: "Neon Horizon".to_string(),
            album: "Chrome Dreams".to_string(),
            album_artist: "Neon Horizon".to_string(),
            source_app: "demo".to_string(),
            source_name: "Modo Demo".to_string(),
            status: "playing".to_string(),
            position_ms: elapsed_ms % DEMO_DURATION_MS,
            duration_ms: DEMO_DURATION_MS,
            server_time_ms: now_unix_ms(),
            artwork_id: "demo".to_string(),
            has_artwork: true,
            demo: true,
        }
    } else {
        g.media.clone()
    };

    PublicStatePayload {
        media,
        config: g.music_config.clone(),
        active_skin: g.music_config.active_skin.clone(),
        skins: g.skins.clone(),
        sessions: g.sessions.clone(),
        demo_mode: g.demo_mode,
        server_port: port,
        widget_url,
    }
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn iso_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}", secs)
}

pub fn normalize_platform(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "kick" => "kick",
        "youtube" | "yt" => "youtube",
        _ => "twitch",
    }
}

fn mask_secret_field(map: &mut Map<String, Value>, field: &str, flag_field: &str) {
    let has = map
        .get(field)
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    map.insert(flag_field.to_string(), Value::Bool(has));
    if has {
        map.insert(
            field.to_string(),
            Value::String("***configured***".to_string()),
        );
    }
}

fn build_labels_payload(companion: &Value) -> Value {
    json!({
        "latestFollower": companion.get("latestFollower").cloned().unwrap_or(Value::Null),
        "latestFollowerByPlatform": companion.get("latestFollowerByPlatform").cloned().unwrap_or_else(|| json!({ "twitch": "", "kick": "", "youtube": "" })),
        "latestSubscriber": companion.get("latestSubscriber").cloned().unwrap_or(Value::Null),
        "latestSubscriberByPlatform": companion.get("latestSubscriberByPlatform").cloned().unwrap_or_else(|| json!({ "twitch": "", "kick": "", "youtube": "" })),
        "latestCheer": companion.get("latestCheer").cloned().unwrap_or(Value::Null),
        "latestRaid": companion.get("latestRaid").cloned().unwrap_or(Value::Null),
        "subGoal": companion.get("subGoal").cloned().unwrap_or(Value::Null),
        "followGoal": companion.get("followGoal").cloned().unwrap_or(Value::Null)
    })
}

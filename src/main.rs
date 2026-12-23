#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_viz;
mod chat_router;
mod community;
mod crypto_util;
mod desktop;
mod emotes;
mod kick_client;
mod media;
mod obs_client;
mod server;
mod skins;
mod smtc;
mod state;
mod tray;
mod twitch_eventsub;
mod twitch_irc;
mod winhttp_client;
mod ws_hub;
mod youtube_client;
mod zip_util;

use crate::audio_viz::AudioViz;
use crate::chat_router::{ChatRouter, PlatformChatSender};
use crate::community::CommunityEngine;
use crate::emotes::EmoteEngine;
use crate::kick_client::KickClient;
use crate::obs_client::OBSClient;
use crate::server::{bind_and_spawn_server, ServerCtx};
use crate::skins::{ensure_default_skins, scan_skins};
use crate::state::AppState;
use crate::twitch_eventsub::TwitchEventSubClient;
use crate::twitch_irc::{TwitchChatSender, TwitchIRCClient};
use crate::ws_hub::WsHub;
use crate::youtube_client::YouTubeClient;
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

struct CliOptions {
    port_override: Option<u16>,
    no_browser: bool,
    browser_mode: bool,
    no_tray: bool,
    portable_dir: Option<PathBuf>,
}

fn parse_cli() -> CliOptions {
    let mut opts = CliOptions {
        port_override: None,
        no_browser: false,
        browser_mode: false,
        no_tray: false,
        portable_dir: None,
    };

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                if let Some(val) = args.next() {
                    if let Ok(p) = val.parse::<u16>() {
                        if p > 0 {
                            opts.port_override = Some(p);
                        }
                    }
                }
            }
            "--no-browser" => opts.no_browser = true,
            "--browser" => opts.browser_mode = true,
            "--no-tray" => opts.no_tray = true,
            "--portable-dir" => {
                if let Some(val) = args.next() {
                    if !val.trim().is_empty() {
                        opts.portable_dir = Some(PathBuf::from(val));
                    }
                }
            }
            _ => {}
        }
    }
    opts
}

fn resolve_portable_dir(override_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir;
    }
    if let Ok(exe_path) = env::current_exe() {
        if let Some(parent) = exe_path.parent() {
            return parent.to_path_buf();
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn main() {
    let cli = parse_cli();
    let portable_dir = resolve_portable_dir(cli.portable_dir);
    let skins_dir = portable_dir.join("skins");

    let _mutex_handle = if cli.port_override.is_none() {
        unsafe {
            let handle = CreateMutexW(None, false, w!("Local\\ComfyGamersCompanionSingleInstanceMutex"));
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let target = "http://127.0.0.1:3800/";
                if !cli.no_browser && (cli.browser_mode || !tray::focus_existing_window()) {
                    tray::open_url_or_path(target);
                }
                return;
            }
            handle.ok()
        }
    } else {
        None
    };

    let _ = ensure_default_skins(&skins_dir, false);
    let skins = scan_skins(&skins_dir);
    let ws_hub = Arc::new(WsHub::new());
    let state = Arc::new(AppState::load(portable_dir, skins_dir, skins, ws_hub));
    let preferred_port = cli.port_override.unwrap_or_else(|| state.config_snapshot().port);

    let emotes = Arc::new(EmoteEngine::new());
    let audio_viz = Arc::new(AudioViz::new());
    let community = Arc::new(CommunityEngine::new(Arc::clone(&state)));
    emotes.set_community(Arc::clone(&community));
    let chat_router = Arc::new(ChatRouter::new(
        Arc::clone(&state),
        Arc::clone(&emotes),
        Arc::clone(&community),
    ));
    let irc = Arc::new(TwitchIRCClient::new(
        Arc::clone(&state),
        Arc::clone(&emotes),
        Arc::clone(&chat_router),
    ));
    let eventsub = Arc::new(TwitchEventSubClient::new(
        Arc::clone(&state),
        Arc::clone(&community),
    ));
    let kick = Arc::new(KickClient::new(
        Arc::clone(&state),
        Arc::clone(&emotes),
        Arc::clone(&chat_router),
        Arc::clone(&community),
    ));
    let youtube = Arc::new(YouTubeClient::new(
        Arc::clone(&state),
        Arc::clone(&emotes),
        Arc::clone(&chat_router),
    ));
    chat_router.register_sender(
        "twitch",
        Arc::new(TwitchChatSender::new(Arc::clone(&irc), Arc::clone(&eventsub))),
    );
    chat_router.register_sender("kick", Arc::clone(&kick) as Arc<dyn PlatformChatSender>);
    chat_router.register_sender(
        "youtube",
        Arc::clone(&youtube) as Arc<dyn PlatformChatSender>,
    );
    let obs = Arc::new(OBSClient::new(Arc::clone(&state)));

    let ctx = Arc::new(ServerCtx {
        state: Arc::clone(&state),
        emotes: Arc::clone(&emotes),
        audio_viz: Arc::clone(&audio_viz),
        community: Arc::clone(&community),
        chat_router: Arc::clone(&chat_router),
        irc: Arc::clone(&irc),
        eventsub: Arc::clone(&eventsub),
        kick: Arc::clone(&kick),
        youtube: Arc::clone(&youtube),
        obs: Arc::clone(&obs),
    });

    let _bound_port = match bind_and_spawn_server(ctx, preferred_port) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error iniciando servidor local: {err}");
            return;
        }
    };

    // Start background engines
    smtc::spawn_smtc_thread(Arc::clone(&state));
    audio_viz.spawn(Arc::clone(&state));
    emotes.spawn_load_all(Arc::clone(&state));
    irc.spawn();
    obs.spawn();
    eventsub.spawn_if_configured();
    kick.spawn();
    youtube.spawn();

    let open_on_start = state.config_snapshot().open_dashboard_on_start;
    if cli.no_browser || cli.browser_mode {
        if !cli.no_browser && open_on_start {
            let dash = state.dashboard_url();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(350));
                tray::open_url_or_path(&dash);
            });
        }

        if cli.no_tray {
            while !state.is_shutdown() {
                thread::sleep(Duration::from_millis(250));
            }
        } else {
            tray::run_tray_loop(Arc::clone(&state));
        }
    } else {
        desktop::run_desktop_app(Arc::clone(&state), !cli.no_tray, open_on_start);
    }
}

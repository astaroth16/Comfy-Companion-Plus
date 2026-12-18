use crate::state::{now_unix_ms, AppState, ArtworkData, MediaSessionInfo, MediaState};
use std::collections::HashSet;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::Interface;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IInputStream};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

const FILETIME_UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
const MAX_ARTWORK_BYTES: u64 = 8 * 1024 * 1024;

pub fn spawn_smtc_thread(state: Arc<AppState>) {
    thread::Builder::new()
        .name("nowbar-smtc".to_string())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            run_smtc_loop(&state);
            unsafe {
                CoUninitialize();
            }
        })
        .expect("Failed to spawn SMTC thread");
}

fn run_smtc_loop(state: &AppState) {
    let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
    let mut last_track_key = String::new();
    let mut cached_artwork: Option<Arc<ArtworkData>> = None;
    let mut artwork_attempts: u8 = 0;
    let mut last_artwork_try = Instant::now() - Duration::from_secs(10);
    let mut anchor_pos_ms: u64 = 0;
    let mut anchor_instant = Instant::now();
    let mut last_reported_raw_pos: u64 = 0;

    while !state.is_shutdown() {
        let mut active_playing = false;
        if manager.is_none() {
            match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                .and_then(|op| op.get())
            {
                Ok(mgr) => manager = Some(mgr),
                Err(_) => {
                    thread::sleep(Duration::from_millis(1500));
                    continue;
                }
            }
        }

        let Some(mgr) = manager.as_ref() else {
            continue;
        };

        let cfg = state.config_snapshot();
        let poll_result = read_snapshot(mgr, &cfg.preferred_source, &cfg.ignored_sources);

        match poll_result {
            Ok((sessions, selected)) => {
                if let Some((session, mut media)) = selected {
                    active_playing = media.status == "playing";
                    let track_key = format!(
                        "{}|{}|{}|{}",
                        media.source_app, media.title, media.artist, media.album
                    );

                    if track_key != last_track_key {
                        last_track_key = track_key.clone();
                        cached_artwork = None;
                        artwork_attempts = 0;
                        anchor_pos_ms = media.position_ms;
                        anchor_instant = Instant::now();
                        last_reported_raw_pos = media.position_ms;
                    } else if media.position_ms != last_reported_raw_pos {
                        anchor_pos_ms = media.position_ms;
                        anchor_instant = Instant::now();
                        last_reported_raw_pos = media.position_ms;
                    } else if media.status == "playing" {
                        // Advance position smoothly if Windows timeline timestamp didn't update yet
                        let elapsed = anchor_instant.elapsed().as_millis() as u64;
                        let interpolated = anchor_pos_ms.saturating_add(elapsed);
                        if media.duration_ms > 0 {
                            media.position_ms = interpolated.min(media.duration_ms);
                        } else {
                            media.position_ms = interpolated;
                        }
                    }

                    let mut artwork_changed = false;
                    if cached_artwork.is_none()
                        && artwork_attempts < 5
                        && last_artwork_try.elapsed() >= Duration::from_millis(450)
                    {
                        artwork_attempts += 1;
                        last_artwork_try = Instant::now();
                        if let Some(art) = read_session_artwork(&session) {
                            cached_artwork = Some(Arc::new(art));
                            artwork_changed = true;
                        }
                    }

                    if let Some(art) = &cached_artwork {
                        media.artwork_id = art.id.clone();
                        media.has_artwork = true;
                    } else {
                        media.artwork_id.clear();
                        media.has_artwork = false;
                    }

                    state.update_media(
                        media,
                        sessions,
                        if artwork_changed { cached_artwork.clone() } else { None },
                        artwork_changed,
                    );
                } else {
                    let had_track = !last_track_key.is_empty() || cached_artwork.is_some();
                    last_track_key.clear();
                    cached_artwork = None;
                    artwork_attempts = 0;
                    state.update_media(MediaState::default(), sessions, None, had_track);
                }
            }
            Err(_) => {
                // Reset manager on COM/RPC hiccup so next iteration re-acquires it cleanly
                manager = None;
            }
        }

        thread::sleep(Duration::from_millis(if active_playing { 250 } else { 650 }));
    }
}

struct SessionCandidate {
    session: GlobalSystemMediaTransportControlsSession,
    info: MediaSessionInfo,
    is_current: bool,
}

fn read_snapshot(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
    preferred_source: &str,
    ignored_sources: &[String],
) -> windows::core::Result<(
    Vec<MediaSessionInfo>,
    Option<(GlobalSystemMediaTransportControlsSession, MediaState)>,
)> {
    let current_id = mgr
        .GetCurrentSession()
        .ok()
        .and_then(|s| s.SourceAppUserModelId().ok())
        .map(|h| h.to_string())
        .unwrap_or_default();

    let ignored_lower: HashSet<String> = ignored_sources
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let raw_sessions = mgr.GetSessions()?;
    let count = raw_sessions.Size()?;

    let mut candidates = Vec::with_capacity(count as usize);
    let mut session_infos = Vec::with_capacity(count as usize);

    for i in 0..count {
        let Ok(session) = raw_sessions.GetAt(i) else {
            continue;
        };
        let app_id = session
            .SourceAppUserModelId()
            .map(|s| s.to_string())
            .unwrap_or_default();
        if app_id.is_empty() {
            continue;
        }
        let status_str = session
            .GetPlaybackInfo()
            .and_then(|p| p.PlaybackStatus())
            .map(playback_status_str)
            .unwrap_or("stopped")
            .to_string();

        let display_name = friendly_app_name(&app_id);
        let info = MediaSessionInfo {
            id: app_id.clone(),
            display_name,
            status: status_str,
        };
        session_infos.push(info.clone());

        let app_lower = app_id.to_ascii_lowercase();
        if ignored_lower.contains(&app_lower) {
            continue;
        }

        candidates.push(SessionCandidate {
            is_current: !current_id.is_empty() && app_id == current_id,
            session,
            info,
        });
    }

    let chosen_idx = select_candidate_index(&candidates, preferred_source);
    let Some(idx) = chosen_idx else {
        return Ok((session_infos, None));
    };

    let chosen = candidates.swap_remove(idx);
    let media = build_media_state(&chosen.session, &chosen.info);
    Ok((session_infos, Some((chosen.session, media))))
}

fn select_candidate_index(candidates: &[SessionCandidate], preferred_source: &str) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }

    let pref = preferred_source.trim();
    if !pref.is_empty() && !pref.eq_ignore_ascii_case("auto") {
        let pref_lower = pref.to_ascii_lowercase();
        if let Some(pos) = candidates.iter().position(|c| c.info.id.eq_ignore_ascii_case(pref)) {
            return Some(pos);
        }
        if let Some(pos) = candidates.iter().position(|c| {
            c.info.id.to_ascii_lowercase().contains(&pref_lower)
                || c.info.display_name.to_ascii_lowercase().contains(&pref_lower)
        }) {
            return Some(pos);
        }
    }

    // Priority: current & playing -> any playing -> current & paused -> any paused -> current -> first
    if let Some(pos) = candidates
        .iter()
        .position(|c| c.is_current && c.info.status == "playing")
    {
        return Some(pos);
    }
    if let Some(pos) = candidates.iter().position(|c| c.info.status == "playing") {
        return Some(pos);
    }
    if let Some(pos) = candidates
        .iter()
        .position(|c| c.is_current && c.info.status == "paused")
    {
        return Some(pos);
    }
    if let Some(pos) = candidates.iter().position(|c| c.info.status == "paused") {
        return Some(pos);
    }
    if let Some(pos) = candidates.iter().position(|c| c.is_current) {
        return Some(pos);
    }
    Some(0)
}

fn build_media_state(
    session: &GlobalSystemMediaTransportControlsSession,
    info: &MediaSessionInfo,
) -> MediaState {
    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();
    let mut album_artist = String::new();

    if let Ok(op) = session.TryGetMediaPropertiesAsync() {
        if let Ok(props) = op.get() {
            title = props.Title().map(|h| h.to_string()).unwrap_or_default();
            artist = props.Artist().map(|h| h.to_string()).unwrap_or_default();
            album = props.AlbumTitle().map(|h| h.to_string()).unwrap_or_default();
            album_artist = props.AlbumArtist().map(|h| h.to_string()).unwrap_or_default();
        }
    }

    let mut position_ms = 0u64;
    let mut duration_ms = 0u64;

    if let Ok(timeline) = session.GetTimelineProperties() {
        let start_ticks = timeline.StartTime().map(|t| t.Duration).unwrap_or(0);
        let end_ticks = timeline.EndTime().map(|t| t.Duration).unwrap_or(0);
        let pos_ticks = timeline.Position().map(|t| t.Duration).unwrap_or(0);
        let last_updated_ticks = timeline
            .LastUpdatedTime()
            .map(|dt| dt.UniversalTime)
            .unwrap_or(0);

        let now_ft = current_filetime_ticks();
        let (pos, dur) = compute_timeline_ms(
            start_ticks,
            end_ticks,
            pos_ticks,
            last_updated_ticks,
            now_ft,
            info.status == "playing",
        );
        position_ms = pos;
        duration_ms = dur;
    }

    MediaState {
        title: title.trim().to_string(),
        artist: artist.trim().to_string(),
        album: album.trim().to_string(),
        album_artist: album_artist.trim().to_string(),
        source_app: info.id.clone(),
        source_name: info.display_name.clone(),
        status: info.status.clone(),
        position_ms,
        duration_ms,
        server_time_ms: now_unix_ms(),
        artwork_id: String::new(),
        has_artwork: false,
        demo: false,
    }
}

fn read_session_artwork(session: &GlobalSystemMediaTransportControlsSession) -> Option<ArtworkData> {
    let props = session.TryGetMediaPropertiesAsync().ok()?.get().ok()?;
    let thumb_ref = props.Thumbnail().ok()?;
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_ARTWORK_BYTES {
        return None;
    }

    let content_type = stream
        .ContentType()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let input_stream = stream.cast::<IInputStream>().ok()?;
    let reader = DataReader::CreateDataReader(&input_stream).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.get().ok()?;
    if loaded == 0 {
        return None;
    }

    let mut bytes = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut bytes).ok()?;

    let mime = detect_image_mime(&bytes, &content_type);
    let id = format!("{:016x}", fnv1a_64(&bytes));
    Some(ArtworkData { id, mime, bytes })
}

fn playback_status_str(status: GlobalSystemMediaTransportControlsSessionPlaybackStatus) -> &'static str {
    match status {
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => "playing",
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => "paused",
        _ => "stopped",
    }
}

fn current_filetime_ticks() -> i64 {
    let unix_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    FILETIME_UNIX_EPOCH_TICKS.saturating_add(unix_ns / 100)
}

/// Computes `(position_ms, duration_ms)` from WinRT 100ns ticks, clamping safely.
pub fn compute_timeline_ms(
    start_ticks: i64,
    end_ticks: i64,
    pos_ticks: i64,
    last_updated_filetime: i64,
    now_filetime: i64,
    is_playing: bool,
) -> (u64, u64) {
    let dur_ticks = end_ticks.saturating_sub(start_ticks).max(0);
    let mut rel_pos_ticks = pos_ticks.saturating_sub(start_ticks).max(0);

    if is_playing && last_updated_filetime > 0 && now_filetime > last_updated_filetime {
        let delta = now_filetime - last_updated_filetime;
        // Guard against bogus far-past timestamps (> 12h)
        if delta < 12 * 3600 * 10_000_000 {
            rel_pos_ticks = rel_pos_ticks.saturating_add(delta);
        }
    }

    let duration_ms = (dur_ticks / 10_000) as u64;
    let mut position_ms = (rel_pos_ticks / 10_000) as u64;
    if duration_ms > 0 {
        position_ms = position_ms.min(duration_ms);
    }
    (position_ms, duration_ms)
}

pub fn friendly_app_name(aumid: &str) -> String {
    let lower = aumid.to_ascii_lowercase();
    let known = [
        ("spotify", "Spotify"),
        ("applemusic", "Apple Music"),
        ("apple.music", "Apple Music"),
        ("itunes", "iTunes"),
        ("tidal", "TIDAL"),
        ("deezer", "Deezer"),
        ("amazonmusic", "Amazon Music"),
        ("youtubemusic", "YouTube Music"),
        ("chrome", "Google Chrome"),
        ("msedge", "Microsoft Edge"),
        ("firefox", "Mozilla Firefox"),
        ("brave", "Brave"),
        ("opera", "Opera"),
        ("vivaldi", "Vivaldi"),
        ("vlc", "VLC"),
        ("foobar2000", "foobar2000"),
        ("musicbee", "MusicBee"),
        ("aimp", "AIMP"),
        ("potplayer", "PotPlayer"),
        ("mpc-hc", "MPC-HC"),
        ("zunemusic", "Windows Media Player"),
        ("winamp", "Winamp"),
        ("cider", "Cider"),
    ];

    for (needle, label) in known {
        if lower.contains(needle) {
            return label.to_string();
        }
    }

    let base = aumid.split('!').next().unwrap_or(aumid);
    let tail = base
        .rsplit(['\\', '/', '.'])
        .find(|seg| !seg.is_empty() && !seg.eq_ignore_ascii_case("exe"))
        .unwrap_or(base);

    let mut chars = tail.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Reproductor".to_string(),
    }
}

fn detect_image_mime(bytes: &[u8], fallback: &str) -> String {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png".to_string();
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".to_string();
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp".to_string();
    }
    if bytes.starts_with(b"GIF8") {
        return "image/gif".to_string();
    }
    if !fallback.trim().is_empty() {
        fallback.to_string()
    } else {
        "image/png".to_string()
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_aumids() {
        assert_eq!(friendly_app_name("Spotify.exe"), "Spotify");
        assert_eq!(friendly_app_name("chrome.exe"), "Google Chrome");
        assert_eq!(
            friendly_app_name("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"),
            "Apple Music"
        );
        assert_eq!(friendly_app_name("MSEdge"), "Microsoft Edge");
    }

    #[test]
    fn timeline_clamps_and_advances() {
        let start = 0;
        let end = 180 * 10_000_000;
        let pos = 30 * 10_000_000;
        let updated = 1_000_000_000;
        let now = updated + 5 * 10_000_000;
        let (p, d) = compute_timeline_ms(start, end, pos, updated, now, true);
        assert_eq!(d, 180_000);
        assert_eq!(p, 35_000);

        // Clamp when past duration
        let (p2, _) = compute_timeline_ms(start, end, 179 * 10_000_000, updated, now, true);
        assert_eq!(p2, 180_000);
    }
}

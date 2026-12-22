use crate::crypto_util::{base64_encode, sha256};
use crate::state::{now_unix_ms, AppState};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

struct PendingResponse {
    done: bool,
    result: Result<Value, String>,
}

pub struct OBSClient {
    state: Arc<AppState>,
    write_stream: Mutex<Option<TcpStream>>,
    identified: AtomicBool,
    reconnect_now: AtomicBool,
    req_counter: AtomicU64,
    refresh_in_flight: AtomicBool,
    refresh_pending: AtomicBool,
    last_status_sig: Mutex<(Option<bool>, String)>,
    pending: Mutex<HashMap<String, Arc<(Mutex<PendingResponse>, Condvar)>>>,
}

impl OBSClient {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            write_stream: Mutex::new(None),
            identified: AtomicBool::new(false),
            reconnect_now: AtomicBool::new(false),
            req_counter: AtomicU64::new(1),
            refresh_in_flight: AtomicBool::new(false),
            refresh_pending: AtomicBool::new(false),
            last_status_sig: Mutex::new((None, String::new())),
            pending: Mutex::new(HashMap::new()),
        }
    }

    fn set_obs_status(&self, connected: bool, err: String) {
        let should_update = {
            let Ok(mut g) = self.last_status_sig.lock() else {
                return;
            };
            if g.0 == Some(connected) && g.1 == err {
                false
            } else {
                *g = (Some(connected), err.clone());
                true
            }
        };
        if should_update {
            self.state.update_runtime_status(|st| {
                st.obs_connected = connected;
                st.obs_error = err;
            });
        }
    }

    fn schedule_refresh_scenes(self: &Arc<Self>) {
        self.refresh_pending.store(true, Ordering::Release);
        if self.refresh_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let obs_clone = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("obs-scenes-refresh".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                while obs_clone.refresh_pending.swap(false, Ordering::AcqRel) {
                    if obs_clone.state.is_shutdown() || !obs_clone.identified.load(Ordering::Relaxed) {
                        break;
                    }
                    obs_clone.refresh_scenes();
                }
                obs_clone.refresh_in_flight.store(false, Ordering::Release);
                if obs_clone.refresh_pending.load(Ordering::Acquire)
                    && !obs_clone.state.is_shutdown()
                    && obs_clone.identified.load(Ordering::Relaxed)
                {
                    obs_clone.schedule_refresh_scenes();
                }
            });
    }

    pub fn reconnect(&self) {
        self.reconnect_now.store(true, Ordering::Relaxed);
        if let Ok(mut g) = self.write_stream.lock() {
            if let Some(s) = g.take() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }

    pub fn spawn(self: &Arc<Self>) {
        let obs = Arc::clone(self);
        std::thread::Builder::new()
            .name("obs-ws".to_string())
            .spawn(move || obs.run_loop())
            .ok();
    }

    fn run_loop(self: &Arc<Self>) {
        while !self.state.is_shutdown() {
            let comp = self.state.companion_snapshot();
            let host = comp
                .get("obsConfig")
                .and_then(|c| c.get("host"))
                .and_then(|v| v.as_str())
                .unwrap_or("127.0.0.1")
                .to_string();
            let port = comp
                .get("obsConfig")
                .and_then(|c| c.get("port"))
                .and_then(|v| v.as_u64())
                .unwrap_or(4455) as u16;
            let password = comp
                .get("obsConfig")
                .and_then(|c| c.get("password"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let addr_opt = (host.as_str(), port)
                .to_socket_addrs()
                .ok()
                .and_then(|mut it| it.next());
            let Some(addr) = addr_opt else {
                self.set_obs_status(
                    false,
                    format!("No se pudo resolver el host OBS '{host}:{port}'."),
                );
                for _ in 0..16 {
                    if self.state.is_shutdown() || self.reconnect_now.swap(false, Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                continue;
            };

            match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                Ok(mut stream) => {
                    let _ = stream.set_nodelay(true);
                    match Self::perform_ws_handshake(&mut stream, &host, port) {
                        Ok(_) => {
                            if let Ok(writer) = stream.try_clone() {
                                if let Ok(mut g) = self.write_stream.lock() {
                                    *g = Some(writer);
                                }
                                self.read_loop(stream, &password);
                            }
                        }
                        Err(e) => {
                            self.set_obs_status(false, format!("Handshake OBS rechazado: {e}"));
                        }
                    }
                }
                Err(_) => {
                    self.set_obs_status(
                        false,
                        format!(
                            "No se pudo conectar a OBS en {host}:{port}. Verifica que OBS esté abierto y activa Herramientas → Ajustes del servidor WebSocket."
                        ),
                    );
                }
            }

            self.identified.store(false, Ordering::Relaxed);
            if let Ok(mut g) = self.write_stream.lock() {
                *g = None;
            }
            self.fail_all_pending();
            self.state.update_runtime_status(|st| {
                if st.obs_connected {
                    st.obs_connected = false;
                }
            });
            if let Ok(mut sig) = self.last_status_sig.lock() {
                sig.0 = Some(false);
            }

            for _ in 0..16 {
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

    fn perform_ws_handshake(stream: &mut TcpStream, host: &str, port: u16) -> Result<(), String> {
        let nonce = now_unix_ms().wrapping_mul(6364136223846793005).wrapping_add(1);
        let key_str = format!("{:016x}", nonce);
        let sec_key = base64_encode(key_str.as_bytes());
        let req = format!(
            "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {sec_key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;

        // Read HTTP response headers byte-by-byte so BufReader never swallows the initial op:0 Hello frame.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
        let mut hdr_bytes = Vec::with_capacity(512);
        let mut b = [0u8; 1];
        loop {
            stream.read_exact(&mut b).map_err(|e| e.to_string())?;
            hdr_bytes.push(b[0]);
            if hdr_bytes.ends_with(b"\r\n\r\n") || hdr_bytes.ends_with(b"\n\n") {
                break;
            }
            if hdr_bytes.len() > 8192 {
                return Err("OBS WS handshake header too large".to_string());
            }
        }
        let hdr_str = String::from_utf8_lossy(&hdr_bytes);
        let status_line = hdr_str.lines().next().unwrap_or("");
        if !status_line.contains("101") {
            return Err(format!("OBS WS handshake rejected ({status_line})"));
        }
        Ok(())
    }

    fn read_loop(self: &Arc<Self>, mut stream: TcpStream, password: &str) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(6)));
        let mut frag_buf: Vec<u8> = Vec::new();
        let mut frag_active = false;
        let mut last_activity = Instant::now();

        loop {
            if self.state.is_shutdown() || self.reconnect_now.load(Ordering::Relaxed) {
                break;
            }
            let (fin, opcode, payload) = match read_server_frame(&mut stream) {
                Ok(frame) => {
                    last_activity = Instant::now();
                    frame
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    if self.state.is_shutdown() || self.reconnect_now.load(Ordering::Relaxed) {
                        break;
                    }
                    if last_activity.elapsed() > Duration::from_secs(20) {
                        break;
                    }
                    let _ = self.send_raw_frame(0x9, b"hb");
                    continue;
                }
                Err(_) => break,
            };

            match opcode {
                0x8 => {
                    let close_msg = if payload.len() >= 2 {
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        let reason = String::from_utf8_lossy(&payload[2..]).to_string();
                        if code == 4009 {
                            "OBS rechazó la contraseña WebSocket (código 4009). En OBS ve a Herramientas → Ajustes del servidor WebSocket → Mostrar información de conexión y pega la contraseña arriba.".to_string()
                        } else if !reason.is_empty() {
                            format!("OBS cerró la conexión ({code}: {reason})")
                        } else {
                            format!("OBS cerró la conexión (código {code})")
                        }
                    } else {
                        "OBS cerró la conexión WebSocket".to_string()
                    };
                    self.set_obs_status(false, close_msg);
                    break;
                }
                0x9 => {
                    let _ = self.send_raw_frame(0x0a, &payload);
                }
                0x0a => {}
                0x1 => {
                    if fin {
                        frag_buf.clear();
                        frag_active = false;
                        if let Ok(text) = std::str::from_utf8(&payload) {
                            if let Ok(msg) = serde_json::from_str::<Value>(text) {
                                if !self.handle_message(&msg, password) {
                                    break;
                                }
                            }
                        }
                    } else {
                        frag_buf = payload;
                        frag_active = true;
                    }
                }
                0x0 => {
                    if frag_active {
                        if frag_buf.len().saturating_add(payload.len()) > 4 * 1024 * 1024 {
                            frag_buf.clear();
                            break;
                        }
                        frag_buf.extend_from_slice(&payload);
                        if fin {
                            let full = std::mem::take(&mut frag_buf);
                            frag_active = false;
                            if let Ok(text) = std::str::from_utf8(&full) {
                                if let Ok(msg) = serde_json::from_str::<Value>(text) {
                                    if !self.handle_message(&msg, password) {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_message(self: &Arc<Self>, msg: &Value, password: &str) -> bool {
        let op = msg.get("op").and_then(|v| v.as_u64()).unwrap_or(99);
        let d = msg.get("d").cloned().unwrap_or_else(|| json!({}));

        match op {
            0 => {
                let mut identify = json!({ "rpcVersion": 1 });
                if let Some(auth) = d.get("authentication") {
                    if password.is_empty() {
                        self.set_obs_status(
                            false,
                            "OBS WebSocket pide contraseña. En OBS abre Herramientas → Ajustes del servidor WebSocket → Mostrar información de conexión, copia la contraseña y pégala aquí.".to_string(),
                        );
                        return false;
                    } else {
                        let salt = auth.get("salt").and_then(|v| v.as_str()).unwrap_or("");
                        let challenge = auth.get("challenge").and_then(|v| v.as_str()).unwrap_or("");
                        let secret = base64_encode(&sha256(format!("{password}{salt}").as_bytes()));
                        let auth_resp =
                            base64_encode(&sha256(format!("{secret}{challenge}").as_bytes()));
                        identify["authentication"] = Value::String(auth_resp);
                    }
                }
                let _ = self.send_json(&json!({ "op": 1, "d": identify }));
            }
            2 => {
                self.identified.store(true, Ordering::Relaxed);
                self.set_obs_status(true, String::new());
                self.schedule_refresh_scenes();
            }
            5 => {
                let ev_type = d.get("eventType").and_then(|v| v.as_str()).unwrap_or("");
                if ev_type == "CurrentProgramSceneChanged" {
                    let sc = d
                        .get("eventData")
                        .and_then(|e| e.get("sceneName"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    self.state.update_runtime_status(|st| {
                        st.obs_connected = true;
                        st.obs_current_scene = sc;
                    });
                } else if ev_type == "SceneListChanged" {
                    self.schedule_refresh_scenes();
                }
            }
            7 => {
                let req_id = d
                    .get("requestId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let pair_opt = self
                    .pending
                    .lock()
                    .ok()
                    .and_then(|mut map| map.remove(&req_id));
                if let Some(pair) = pair_opt {
                    let ok = d
                        .get("requestStatus")
                        .and_then(|s| s.get("result"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let res = if ok {
                        Ok(d.get("responseData").cloned().unwrap_or_else(|| json!({})))
                    } else {
                        let comment = d
                            .get("requestStatus")
                            .and_then(|s| s.get("comment"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("Error OBS");
                        Err(comment.to_string())
                    };
                    if let Ok(mut guard) = pair.0.lock() {
                        guard.done = true;
                        guard.result = res;
                        pair.1.notify_all();
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn send_json(&self, val: &Value) -> Result<(), String> {
        let s = val.to_string();
        self.send_raw_frame(0x1, s.as_bytes())
    }

    fn send_raw_frame(&self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let seq = self.req_counter.fetch_add(1, Ordering::Relaxed);
        let mask = ((now_unix_ms() ^ seq).wrapping_mul(0x9E37_79B9_7F4A_7C15) as u32).to_be_bytes();
        let mut g = self.write_stream.lock().map_err(|_| "OBS lock error".to_string())?;
        let stream = g
            .as_mut()
            .ok_or_else(|| "OBS WebSocket no está conectado".to_string())?;
        write_masked_client_frame(stream, opcode, payload, mask).map_err(|e| e.to_string())
    }

    fn fail_all_pending(&self) {
        let drained: Vec<_> = {
            let Ok(mut map) = self.pending.lock() else {
                return;
            };
            map.drain().map(|(_, p)| p).collect()
        };
        for pair in drained {
            if let Ok(mut g) = pair.0.lock() {
                g.done = true;
                g.result = Err("OBS desconectado".to_string());
                pair.1.notify_all();
            }
        }
    }

    pub fn request(&self, request_type: &str, request_data: Value) -> Result<Value, String> {
        if !self.identified.load(Ordering::Relaxed) {
            return Err("OBS WebSocket no está conectado (verificá que OBS esté abierto).".to_string());
        }
        let req_id = format!("req-{}", self.req_counter.fetch_add(1, Ordering::Relaxed));
        let pair = Arc::new((
            Mutex::new(PendingResponse {
                done: false,
                result: Err("Timeout".to_string()),
            }),
            Condvar::new(),
        ));

        if let Ok(mut map) = self.pending.lock() {
            map.insert(req_id.clone(), Arc::clone(&pair));
        }

        if let Err(e) = self.send_json(&json!({
            "op": 6,
            "d": {
                "requestType": request_type,
                "requestId": req_id,
                "requestData": request_data
            }
        })) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&req_id);
            }
            return Err(e);
        }

        let (timed_out, res) = {
            let guard = pair.0.lock().map_err(|_| "Mutex poisoned".to_string())?;
            let (guard, _) = pair
                .1
                .wait_timeout_while(guard, Duration::from_secs(4), |p| !p.done)
                .map_err(|_| "Timeout esperando respuesta de OBS".to_string())?;
            (!guard.done, guard.result.clone())
        };
        if timed_out {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&req_id);
            }
            return Err(format!("Timeout esperando respuesta de OBS para {request_type}"));
        }
        res
    }

    pub fn refresh_scenes(&self) {
        if let Ok(data) = self.request("GetSceneList", json!({})) {
            let current = data
                .get("currentProgramSceneName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mut scenes: Vec<String> = data
                .get("scenes")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.get("sceneName").and_then(|n| n.as_str()).map(|x| x.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            scenes.reverse();

            self.state.update_runtime_status(|st| {
                st.obs_connected = true;
                st.obs_current_scene = current;
                st.obs_scenes = scenes;
            });
        }
    }

    pub fn set_scene(&self, scene_name: &str) -> Result<Value, String> {
        self.request("SetCurrentProgramScene", json!({ "sceneName": scene_name }))?;
        self.state.update_runtime_status(|st| {
            st.obs_current_scene = scene_name.to_string();
        });
        Ok(json!({ "currentScene": scene_name }))
    }

    pub fn apply_companion_sources(
        &self,
        base_url: &str,
        include_music: bool,
        use_nowbar_widget: bool,
    ) -> Result<Value, String> {
        if !self.identified.load(Ordering::Relaxed) {
            return Err("OBS no está conectado por WebSocket (verificá que OBS esté abierto).".to_string());
        }

        let mut mapping = vec![
            ("Chat Twitch", format!("{base_url}/widgets/chat.html"), 500, 800),
            ("Chat Multicanal", format!("{base_url}/widgets/chat.html"), 500, 800),
            ("Chat", format!("{base_url}/widgets/chat.html"), 500, 800),
            ("Ultimo Follow", format!("{base_url}/widgets/last-follow.html"), 190, 45),
            ("Ultimo sub", format!("{base_url}/widgets/last-sub.html"), 190, 45),
            (
                "Alerta seguidor",
                format!("{base_url}/widgets/alerts.html?filter=follow,raid,cheer,redemption"),
                800,
                450,
            ),
            (
                "Alerta Sub",
                format!("{base_url}/widgets/alerts.html?filter=sub,resub,giftsub"),
                800,
                450,
            ),
            ("Combo Emotes", format!("{base_url}/widgets/emote-combo.html"), 600, 400),
        ];

        if include_music {
            let music_url = if use_nowbar_widget {
                format!("{base_url}/widget")
            } else {
                format!("{base_url}/widgets/music.html")
            };
            mapping.push(("Music Player", music_url, 500, 200));
        }

        let comp = self.state.companion_snapshot();
        let mut backups = comp
            .get("obsSourceBackups")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let mut updated = Vec::new();

        for (input_name, url, width, height) in mapping {
            if let Ok(current) = self.request("GetInputSettings", json!({ "inputName": input_name })) {
                let mut settings = current
                    .get("inputSettings")
                    .and_then(|v| v.as_object())
                    .cloned()
                    .unwrap_or_default();
                if let Some(prev_url) = settings.get("url").and_then(|v| v.as_str()) {
                    let port = self.state.bound_port();
                    let is_companion_url = prev_url.starts_with(base_url)
                        || prev_url.contains(&format!("127.0.0.1:{port}"))
                        || prev_url.contains(&format!("localhost:{port}"));
                    if !is_companion_url {
                        backups.insert(input_name.to_string(), Value::Object(settings.clone()));
                    }
                }
                settings.insert("url".to_string(), Value::String(url.clone()));
                settings.insert("width".to_string(), Value::from(width));
                settings.insert("height".to_string(), Value::from(height));

                if self
                    .request(
                        "SetInputSettings",
                        json!({
                            "inputName": input_name,
                            "inputSettings": Value::Object(settings),
                            "overlay": true
                        }),
                    )
                    .is_ok()
                {
                    let _ = self.request(
                        "PressInputPropertiesButton",
                        json!({ "inputName": input_name, "propertyName": "refreshnocache" }),
                    );
                    updated.push(json!({ "inputName": input_name, "url": url }));
                }
            }
        }

        let b_len = backups.len();
        self.state.set_companion_field("obsSourceBackups", Value::Object(backups));
        Ok(json!({ "updated": updated, "backupsCount": b_len }))
    }

    pub fn restore_backup_sources(&self) -> Result<Value, String> {
        if !self.identified.load(Ordering::Relaxed) {
            return Err("OBS no está conectado por WebSocket.".to_string());
        }
        let comp = self.state.companion_snapshot();
        let backups = comp
            .get("obsSourceBackups")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let mut restored = Vec::new();

        for (input_name, settings) in backups {
            if self
                .request(
                    "SetInputSettings",
                    json!({
                        "inputName": input_name,
                        "inputSettings": settings,
                        "overlay": true
                    }),
                )
                .is_ok()
            {
                let _ = self.request(
                    "PressInputPropertiesButton",
                    json!({ "inputName": input_name, "propertyName": "refreshnocache" }),
                );
                restored.push(input_name);
            }
        }
        Ok(json!({ "restored": restored }))
    }
}

fn write_masked_client_frame(
    stream: &mut TcpStream,
    opcode: u8,
    payload: &[u8],
    mask: [u8; 4],
) -> std::io::Result<()> {
    let len = payload.len();
    let mut frame = Vec::with_capacity(14 + len);
    frame.push(0x80 | opcode);
    if len < 126 {
        frame.push(0x80 | (len as u8));
    } else if len < 65536 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame)?;
    stream.flush()
}

fn read_server_frame(stream: &mut TcpStream) -> std::io::Result<(bool, u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr)?;
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = (hdr[1] & 0x7f) as u64;

    if len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext)?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext)?;
        len = u64::from_be_bytes(ext);
    }

    if len > 4 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Frame too large",
        ));
    }

    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask)?;
    }
    let mut payload = vec![0u8; len as usize];
    if len > 0 {
        stream.read_exact(&mut payload)?;
    }
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Ok((fin, opcode, payload))
}

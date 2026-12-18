use crate::crypto_util::{base64_encode, sha1};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const WS_MAGIC: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone)]
struct WsClient {
    id: u64,
    stream: Arc<Mutex<TcpStream>>,
}

pub struct WsHub {
    clients: Mutex<Vec<WsClient>>,
    next_id: AtomicU64,
}

impl WsHub {
    pub fn new() -> Self {
        Self {
            clients: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn accept_client(
        &self,
        mut stream: TcpStream,
        sec_key: &str,
        init_payload: Value,
    ) {
        let accept_input = format!("{}{}", sec_key.trim(), WS_MAGIC);
        let accept = base64_encode(&sha1(accept_input.as_bytes()));

        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );

        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(None);
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
        if stream.write_all(response.as_bytes()).is_err() {
            return;
        }
        let _ = stream.flush();

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        let shared = Arc::new(Mutex::new(stream));

        {
            if let Ok(mut guard) = self.clients.lock() {
                guard.push(WsClient {
                    id,
                    stream: Arc::clone(&shared),
                });
            }
        }

        // Send initial state immediately
        self.send_to(&shared, "init", init_payload);

        // Read client frames until disconnect
        self.read_loop(id, reader_stream, &shared);

        if let Ok(mut guard) = self.clients.lock() {
            guard.retain(|c| c.id != id);
        }
    }

    fn read_loop(&self, _id: u64, mut stream: TcpStream, shared: &Arc<Mutex<TcpStream>>) {
        let mut header = [0u8; 2];
        loop {
            if stream.read_exact(&mut header).is_err() {
                break;
            }
            let opcode = header[0] & 0x0f;
            let masked = (header[1] & 0x80) != 0;
            let mut len = (header[1] & 0x7f) as u64;

            if len == 126 {
                let mut ext = [0u8; 2];
                if stream.read_exact(&mut ext).is_err() {
                    break;
                }
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                if stream.read_exact(&mut ext).is_err() {
                    break;
                }
                len = u64::from_be_bytes(ext);
            }

            if len > 2 * 1024 * 1024 {
                break;
            }

            let mut mask = [0u8; 4];
            if masked && stream.read_exact(&mut mask).is_err() {
                break;
            }

            let mut payload = vec![0u8; len as usize];
            if len > 0 && stream.read_exact(&mut payload).is_err() {
                break;
            }
            if masked {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }

            match opcode {
                0x8 => break, // Close
                0x9 => {
                    // Ping -> Pong
                    if let Ok(mut s) = shared.lock() {
                        let _ = write_frame(&mut *s, 0x0a, &payload);
                    }
                }
                0x1 => {
                    if let Ok(text) = std::str::from_utf8(&payload) {
                        if let Ok(v) = serde_json::from_str::<Value>(text) {
                            if v.get("type").and_then(|t| t.as_str()) == Some("ping") {
                                self.send_to(shared, "pong", json!({}));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn send_to(&self, client: &Arc<Mutex<TcpStream>>, msg_type: &str, payload: Value) {
        let frame_json = json!({
            "type": msg_type,
            "timestamp": now_ms(),
            "payload": payload
        })
        .to_string();
        if let Ok(mut s) = client.lock() {
            let _ = write_frame(&mut *s, 0x1, frame_json.as_bytes());
        }
    }

    pub fn broadcast(&self, msg_type: &str, payload: Value) {
        let snapshot: Vec<WsClient> = {
            match self.clients.lock() {
                Ok(guard) if !guard.is_empty() => guard.clone(),
                _ => return,
            }
        };

        let frame_json = json!({
            "type": msg_type,
            "timestamp": now_ms(),
            "payload": payload
        })
        .to_string();
        let bytes = frame_json.as_bytes();

        let mut dead_ids = Vec::new();
        for c in snapshot {
            let ok = if let Ok(mut s) = c.stream.lock() {
                write_frame(&mut *s, 0x1, bytes).is_ok()
            } else {
                false
            };
            if !ok {
                dead_ids.push(c.id);
            }
        }

        if !dead_ids.is_empty() {
            if let Ok(mut guard) = self.clients.lock() {
                guard.retain(|c| !dead_ids.contains(&c.id));
            }
        }
    }
}

pub fn write_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
    let len = payload.len();
    let mut header = Vec::with_capacity(10);
    header.push(0x80 | opcode);
    if len < 126 {
        header.push(len as u8);
    } else if len < 65536 {
        header.push(126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    stream.write_all(&header)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    stream.flush()
}

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, WinHttpWebSocketClose, WinHttpWebSocketCompleteUpgrade,
    WinHttpWebSocketReceive, WinHttpWebSocketSend, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE, WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_BUFFER_TYPE, WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
};

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut c_void);

unsafe impl Send for WinHttpHandle {}
unsafe impl Sync for WinHttpHandle {}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

struct ParsedUrl {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else if let Some(r) = url.strip_prefix("ws://") {
        (false, r)
    } else {
        return Err(format!("Esquema de URL no soportado: {url}"));
    };

    let (authority, path) = match (rest.find('/'), rest.find('?')) {
        (Some(slash), Some(q)) if q < slash => (&rest[..q], format!("/{}", &rest[q..])),
        (Some(slash), _) => (&rest[..slash], rest[slash..].to_string()),
        (None, Some(q)) => (&rest[..q], format!("/{}", &rest[q..])),
        (None, None) => (rest, "/".to_string()),
    };

    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.contains(']') => {
            let parsed_port = p
                .parse::<u16>()
                .map_err(|_| format!("Puerto inválido en URL: {url}"))?;
            (h.to_string(), parsed_port)
        }
        _ => (authority.to_string(), if secure { 443 } else { 80 }),
    };

    Ok(ParsedUrl {
        secure,
        host,
        port,
        path,
    })
}

fn open_session(user_agent: &str) -> Result<WinHttpHandle, String> {
    let w_ua = to_wide(user_agent);
    let mut h = unsafe {
        WinHttpOpen(
            PCWSTR(w_ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if h.is_null() {
        h = unsafe {
            WinHttpOpen(
                PCWSTR(w_ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
    }
    if h.is_null() {
        return Err("WinHttpOpen falló".to_string());
    }
    Ok(WinHttpHandle(h))
}

fn shared_http_session() -> Result<&'static WinHttpHandle, String> {
    static SESSION: OnceLock<Result<WinHttpHandle, String>> = OnceLock::new();
    match SESSION.get_or_init(|| open_session("ComfyGamersCompanion/3.2")) {
        Ok(h) => Ok(h),
        Err(e) => Err(e.clone()),
    }
}

pub fn http_request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout_ms: i32,
) -> Result<HttpResponse, String> {
    let parsed = parse_url(url)?;
    let session = shared_http_session()?;

    let w_host = to_wide(&parsed.host);
    let conn_raw = unsafe { WinHttpConnect(session.0, PCWSTR(w_host.as_ptr()), parsed.port, 0) };
    if conn_raw.is_null() {
        return Err(format!("WinHttpConnect falló hacia {}:{}", parsed.host, parsed.port));
    }
    let conn = WinHttpHandle(conn_raw);

    let w_method = to_wide(method);
    let w_path = to_wide(&parsed.path);
    let flags = if parsed.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };

    let req_raw = unsafe {
        WinHttpOpenRequest(
            conn.0,
            PCWSTR(w_method.as_ptr()),
            PCWSTR(w_path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        return Err("WinHttpOpenRequest falló".to_string());
    }
    let req = WinHttpHandle(req_raw);

    unsafe {
        let _ = WinHttpSetTimeouts(req.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    if !headers.is_empty() {
        let mut header_str = String::new();
        for (k, v) in headers {
            header_str.push_str(k);
            header_str.push_str(": ");
            header_str.push_str(v);
            header_str.push_str("\r\n");
        }
        let w_headers: Vec<u16> = header_str.encode_utf16().collect();
        unsafe {
            WinHttpAddRequestHeaders(
                req.0,
                &w_headers,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| format!("WinHttpAddRequestHeaders falló: {e}"))?;
        }
    }

    let (body_ptr, body_len) = match body {
        Some(b) if !b.is_empty() => (Some(b.as_ptr() as *const c_void), b.len() as u32),
        _ => (None, 0),
    };

    unsafe {
        WinHttpSendRequest(req.0, None, body_ptr, body_len, body_len, 0)
            .map_err(|e| format!("WinHttpSendRequest falló: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse falló: {e}"))?;
    }

    let mut status_code: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let mut index: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32) as *mut c_void),
            &mut size,
            &mut index,
        )
        .map_err(|e| format!("WinHttpQueryHeaders falló: {e}"))?;
    }

    let mut out_body = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut bytes_read: u32 = 0;
        unsafe {
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr() as *mut c_void,
                chunk.len() as u32,
                &mut bytes_read,
            )
            .map_err(|e| format!("WinHttpReadData falló: {e}"))?;
        }
        if bytes_read == 0 {
            break;
        }
        out_body.extend_from_slice(&chunk[..bytes_read as usize]);
        if out_body.len() > 32 * 1024 * 1024 {
            break;
        }
    }

    Ok(HttpResponse {
        status: status_code as u16,
        body: out_body,
    })
}

pub struct WinHttpWebSocket {
    ws: WinHttpHandle,
    _conn: WinHttpHandle,
    _session: WinHttpHandle,
    send_lock: Mutex<()>,
}

impl WinHttpWebSocket {
    #[allow(dead_code)]
    pub fn connect(url: &str) -> Result<Self, String> {
        Self::connect_with_recv_timeout(url, 0)
    }

    pub fn connect_with_recv_timeout(url: &str, recv_timeout_ms: i32) -> Result<Self, String> {
        Self::connect_with_headers_and_timeout(url, &[], recv_timeout_ms)
    }

    pub fn connect_with_headers_and_timeout(
        url: &str,
        headers: &[(&str, &str)],
        recv_timeout_ms: i32,
    ) -> Result<Self, String> {
        let parsed = parse_url(url)?;
        let session = open_session("ComfyGamersCompanion/3.2")?;
        unsafe {
            let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, recv_timeout_ms);
        }

        let w_host = to_wide(&parsed.host);
        let conn_raw =
            unsafe { WinHttpConnect(session.0, PCWSTR(w_host.as_ptr()), parsed.port, 0) };
        if conn_raw.is_null() {
            return Err(format!("WinHttpConnect WS falló hacia {}", parsed.host));
        }
        let conn = WinHttpHandle(conn_raw);

        let w_get = to_wide("GET");
        let w_path = to_wide(&parsed.path);
        let flags = if parsed.secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };

        let req_raw = unsafe {
            WinHttpOpenRequest(
                conn.0,
                PCWSTR(w_get.as_ptr()),
                PCWSTR(w_path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        };
        if req_raw.is_null() {
            return Err("WinHttpOpenRequest WS falló".to_string());
        }
        let req = WinHttpHandle(req_raw);

        if !headers.is_empty() {
            let mut header_str = String::new();
            for (k, v) in headers {
                header_str.push_str(k);
                header_str.push_str(": ");
                header_str.push_str(v);
                header_str.push_str("\r\n");
            }
            let w_headers: Vec<u16> = header_str.encode_utf16().collect();
            unsafe {
                WinHttpAddRequestHeaders(
                    req.0,
                    &w_headers,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                )
                .map_err(|e| format!("WinHttpAddRequestHeaders WS falló: {e}"))?;
            }
        }

        unsafe {
            WinHttpSetOption(Some(req.0 as *const c_void), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)
                .map_err(|e| format!("WinHttpSetOption WS upgrade falló: {e}"))?;
            WinHttpSendRequest(req.0, None, None, 0, 0, 0)
                .map_err(|e| format!("WinHttpSendRequest WS falló: {e}"))?;
            WinHttpReceiveResponse(req.0, std::ptr::null_mut())
                .map_err(|e| format!("WinHttpReceiveResponse WS falló: {e}"))?;
        }

        let ws_raw = unsafe { WinHttpWebSocketCompleteUpgrade(req.0 as *const c_void, 0) };
        if ws_raw.is_null() {
            return Err("WinHttpWebSocketCompleteUpgrade falló".to_string());
        }
        drop(req);

        Ok(Self {
            ws: WinHttpHandle(ws_raw),
            _conn: conn,
            _session: session,
            send_lock: Mutex::new(()),
        })
    }

    pub fn send_text(&self, text: &str) -> Result<(), String> {
        let _guard = self.send_lock.lock().map_err(|_| "WS lock error".to_string())?;
        let rc = unsafe {
            WinHttpWebSocketSend(
                self.ws.0 as *const c_void,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(text.as_bytes()),
            )
        };
        if rc != 0 {
            return Err(format!("WinHttpWebSocketSend error: {rc}"));
        }
        Ok(())
    }

    pub fn recv_text(&self) -> Result<Option<String>, String> {
        let mut msg = Vec::new();
        let mut buf = [0u8; 8192];

        loop {
            let mut bytes_read: u32 = 0;
            let mut buf_type = WINHTTP_WEB_SOCKET_BUFFER_TYPE(0);
            let rc = unsafe {
                WinHttpWebSocketReceive(
                    self.ws.0 as *const c_void,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut bytes_read,
                    &mut buf_type,
                )
            };
            if rc != 0 {
                return Err(format!("WinHttpWebSocketReceive error: {rc}"));
            }

            if buf_type == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                return Ok(None);
            }

            msg.extend_from_slice(&buf[..bytes_read as usize]);

            if buf_type == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE
                || buf_type == WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE
            {
                break;
            }
            if buf_type != WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE
                && buf_type != WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE
            {
                break;
            }
            if msg.len() > 8 * 1024 * 1024 {
                return Err("Mensaje WebSocket demasiado grande".to_string());
            }
        }

        Ok(Some(String::from_utf8_lossy(&msg).to_string()))
    }

    pub fn close(&self) {
        if let Ok(_guard) = self.send_lock.lock() {
            unsafe {
                let _ = WinHttpWebSocketClose(self.ws.0 as *const c_void, 1000, None, 0);
            }
        }
    }
}

use crate::crypto_util::{base64_decode, percent_encode};
use crate::state::AppState;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};

const MAX_MEDIA_FILES: usize = 2000;

#[derive(Debug, Clone, Serialize)]
pub struct MediaFileEntry {
    pub name: String,
    pub folder: String,
    #[serde(rename = "fullPath")]
    pub full_path: String,
    pub kind: String,
    pub ext: String,
    pub size: u64,
    pub url: String,
}

pub fn classify_ext(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        ".mp3" | ".wav" | ".ogg" | ".m4a" | ".flac" | ".aac" => Some("audio"),
        ".mp4" | ".webm" | ".mov" | ".mkv" => Some("video"),
        ".gif" | ".png" | ".jpg" | ".jpeg" | ".webp" | ".apng" | ".svg" => Some("image"),
        _ => None,
    }
}

pub fn media_mime(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        ".mp3" => "audio/mpeg",
        ".wav" => "audio/wav",
        ".ogg" => "audio/ogg",
        ".m4a" => "audio/mp4",
        ".flac" => "audio/flac",
        ".aac" => "audio/aac",
        ".mp4" => "video/mp4",
        ".webm" => "video/webm",
        ".mov" => "video/quicktime",
        ".mkv" => "video/x-matroska",
        ".gif" => "image/gif",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".webp" => "image/webp",
        ".apng" => "image/apng",
        ".svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

pub fn get_configured_folders(state: &AppState) -> Vec<PathBuf> {
    let comp = state.companion_snapshot();
    let cfg = comp.get("mediaConfig");
    let mut set = Vec::new();
    let mut seen = HashSet::new();

    let push_path = |p: &Path, set: &mut Vec<PathBuf>, seen: &mut HashSet<String>| {
        let abs = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let key = abs.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            set.push(abs);
        }
    };

    push_path(&state.media_dir, &mut set, &mut seen);

    if let Some(active) = cfg.and_then(|c| c.get("activeFolder")).and_then(|v| v.as_str()) {
        if !active.trim().is_empty() {
            push_path(Path::new(active.trim()), &mut set, &mut seen);
        }
    }
    if let Some(arr) = cfg.and_then(|c| c.get("customFolders")).and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.trim().is_empty() {
                    push_path(Path::new(s.trim()), &mut set, &mut seen);
                }
            }
        }
    }
    set
}

pub fn get_active_folder(state: &AppState) -> PathBuf {
    let comp = state.companion_snapshot();
    if let Some(s) = comp
        .get("mediaConfig")
        .and_then(|c| c.get("activeFolder"))
        .and_then(|v| v.as_str())
    {
        if !s.trim().is_empty() {
            return PathBuf::from(s.trim());
        }
    }
    state.media_dir.clone()
}

pub fn add_folder(state: &AppState, folder_path: &str, set_as_active: bool) -> Result<Value, String> {
    let trimmed = folder_path.trim();
    if trimmed.is_empty() {
        return Err("Ruta de carpeta inválida.".to_string());
    }
    let p = PathBuf::from(trimmed);
    if !p.exists() {
        fs::create_dir_all(&p).map_err(|e| format!("No se pudo crear la carpeta: {e}"))?;
    }
    if !p.is_dir() {
        return Err("La ruta indicada no es una carpeta.".to_string());
    }

    let resolved = fs::canonicalize(&p).unwrap_or(p);
    let resolved_str = resolved.to_string_lossy().to_string();

    let mut folders = get_configured_folders(state);
    if !folders
        .iter()
        .any(|f| f.to_string_lossy().eq_ignore_ascii_case(&resolved_str))
    {
        folders.push(resolved);
    }

    let folder_strs: Vec<String> = folders
        .iter()
        .map(|f| f.to_string_lossy().to_string())
        .collect();
    let active = if set_as_active {
        resolved_str.clone()
    } else {
        get_active_folder(state).to_string_lossy().to_string()
    };

    state.update_companion(&json!({
        "mediaConfig": {
            "activeFolder": active,
            "customFolders": folder_strs
        }
    }));

    Ok(json!({
        "activeFolder": active,
        "customFolders": folder_strs,
        "files": scan_all(state)
    }))
}

pub fn remove_folder(state: &AppState, folder_path: &str) -> Result<Value, String> {
    let default_abs = fs::canonicalize(&state.media_dir).unwrap_or_else(|_| state.media_dir.clone());
    let target = fs::canonicalize(Path::new(folder_path.trim()))
        .unwrap_or_else(|_| PathBuf::from(folder_path.trim()));

    if target
        .to_string_lossy()
        .eq_ignore_ascii_case(&default_abs.to_string_lossy())
    {
        return Err("La carpeta media por defecto del proyecto no se puede eliminar.".to_string());
    }

    let target_str = target.to_string_lossy().to_string();
    let filtered: Vec<String> = get_configured_folders(state)
        .into_iter()
        .map(|f| f.to_string_lossy().to_string())
        .filter(|s| !s.eq_ignore_ascii_case(&target_str))
        .collect();

    let raw_active = get_active_folder(state);
    let current_active_abs = fs::canonicalize(&raw_active).unwrap_or(raw_active);
    let current_active_str = current_active_abs.to_string_lossy().to_string();
    let active = if current_active_str.eq_ignore_ascii_case(&target_str) {
        default_abs.to_string_lossy().to_string()
    } else {
        current_active_str
    };

    state.update_companion(&json!({
        "mediaConfig": {
            "activeFolder": active,
            "customFolders": filtered
        }
    }));

    Ok(json!({
        "activeFolder": active,
        "customFolders": filtered,
        "files": scan_all(state)
    }))
}

fn scan_folder_recursive(dir: &Path, max_depth: usize, depth: usize, out: &mut Vec<MediaFileEntry>) {
    if depth > max_depth || out.len() >= MAX_MEDIA_FILES || !dir.exists() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        if out.len() >= MAX_MEDIA_FILES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if ft.is_dir() {
            if !name.starts_with('.') && name != "node_modules" {
                scan_folder_recursive(&path, max_depth, depth + 1, out);
            }
        } else if ft.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_default();
            if let Some(kind) = classify_ext(&ext) {
                let full_path = path.to_string_lossy().to_string();
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                out.push(MediaFileEntry {
                    name,
                    folder: dir.to_string_lossy().to_string(),
                    url: format!("/media-file?path={}", percent_encode(&full_path)),
                    full_path,
                    kind: kind.to_string(),
                    ext,
                    size,
                });
            }
        }
    }
}

pub fn scan_all(state: &AppState) -> Vec<MediaFileEntry> {
    let folders = get_configured_folders(state);
    let mut seen = HashSet::new();
    let mut all = Vec::new();

    for folder in folders {
        if all.len() >= MAX_MEDIA_FILES {
            break;
        }
        let mut list = Vec::new();
        scan_folder_recursive(&folder, 2, 0, &mut list);
        for item in list {
            if all.len() >= MAX_MEDIA_FILES {
                break;
            }
            let key = item.full_path.to_ascii_lowercase();
            if seen.insert(key) {
                all.push(item);
            }
        }
    }
    all
}

pub fn is_allowed_path(state: &AppState, target: &Path) -> bool {
    let resolved = match fs::canonicalize(target) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let resolved_lower = resolved.to_string_lossy().to_ascii_lowercase();

    let comp = state.companion_snapshot();
    let cfg = comp.get("mediaConfig");

    let mut allowed_dirs = Vec::new();
    allowed_dirs.push(fs::canonicalize(&state.media_dir).unwrap_or_else(|_| state.media_dir.clone()));
    if let Some(active) = cfg.and_then(|c| c.get("activeFolder")).and_then(|v| v.as_str()) {
        let t = active.trim();
        if !t.is_empty() {
            allowed_dirs.push(fs::canonicalize(Path::new(t)).unwrap_or_else(|_| PathBuf::from(t)));
        }
    }
    if let Some(arr) = cfg.and_then(|c| c.get("customFolders")).and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    allowed_dirs.push(fs::canonicalize(Path::new(t)).unwrap_or_else(|_| PathBuf::from(t)));
                }
            }
        }
    }

    for f_abs in allowed_dirs {
        let f_lower = f_abs.to_string_lossy().to_ascii_lowercase();
        let f_trim = f_lower.trim_end_matches(std::path::MAIN_SEPARATOR);
        if resolved_lower == f_trim
            || resolved_lower == f_lower
            || resolved_lower.starts_with(&format!("{f_trim}{}", std::path::MAIN_SEPARATOR))
        {
            return true;
        }
    }

    if let Some(arr) = cfg.and_then(|c| c.get("allowedFiles")).and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let f_abs = fs::canonicalize(Path::new(s)).unwrap_or_else(|_| PathBuf::from(s));
                if f_abs.to_string_lossy().eq_ignore_ascii_case(&resolved_lower) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn save_uploaded_file(
    state: &AppState,
    file_name: &str,
    base64_data: &str,
    target_folder: Option<&str>,
) -> Result<MediaFileEntry, String> {
    let raw_name = Path::new(file_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archivo");
    let clean_name: String = raw_name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect();

    let ext = Path::new(&clean_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();

    let kind = classify_ext(&ext).ok_or_else(|| {
        format!("Formato de archivo no soportado ({ext}). Usá imágenes, GIFs, videos o audios.")
    })?;

    let folder = match target_folder {
        Some(tf)
            if !tf.trim().is_empty()
                && Path::new(tf.trim()).is_dir()
                && is_allowed_path(state, Path::new(tf.trim())) =>
        {
            PathBuf::from(tf.trim())
        }
        _ => get_active_folder(state),
    };

    fs::create_dir_all(&folder).map_err(|e| format!("No se pudo crear carpeta destino: {e}"))?;
    let dest = folder.join(&clean_name);

    let b64_slice = match base64_data.split_once(',') {
        Some((_, after)) => after,
        None => base64_data,
    };
    let bytes = base64_decode(b64_slice)?;
    fs::write(&dest, &bytes).map_err(|e| format!("Error guardando archivo: {e}"))?;

    let full_path = dest.to_string_lossy().to_string();
    Ok(MediaFileEntry {
        name: clean_name,
        folder: folder.to_string_lossy().to_string(),
        url: format!("/media-file?path={}", percent_encode(&full_path)),
        full_path,
        kind: kind.to_string(),
        ext,
        size: bytes.len() as u64,
    })
}

pub fn stream_media_file(stream: &mut TcpStream, state: &AppState, file_path: &str, range_header: Option<&str>) {
    let target = Path::new(file_path);
    if file_path.is_empty() || !is_allowed_path(state, target) {
        let msg = b"Acceso denegado: el archivo no pertenece a las carpetas locales configuradas.";
        let hdr = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            msg.len()
        );
        let _ = stream.write_all(hdr.as_bytes());
        let _ = stream.write_all(msg);
        return;
    }

    if !target.is_file() {
        let msg = b"Archivo multimedia no encontrado.";
        let hdr = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            msg.len()
        );
        let _ = stream.write_all(hdr.as_bytes());
        let _ = stream.write_all(msg);
        return;
    }

    let (Ok(mut file), Ok(meta)) = (File::open(target), fs::metadata(target)) else {
        let msg = b"Error abriendo archivo multimedia.";
        let hdr = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            msg.len()
        );
        let _ = stream.write_all(hdr.as_bytes());
        let _ = stream.write_all(msg);
        return;
    };
    let total_size = meta.len();
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    let mime = media_mime(&ext);

    if let Some(range) = range_header {
        if let Some(spec_all) = range.trim().strip_prefix("bytes=") {
            if total_size == 0 {
                let hdr = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(hdr.as_bytes());
                return;
            }
            let spec = spec_all.split(',').next().unwrap_or("").trim();
            if let Some((s_raw, e_raw)) = spec.split_once('-') {
                let s_str = s_raw.trim();
                let e_str = e_raw.trim();
                let parsed_bounds: Option<(u64, u64)> = if s_str.is_empty() {
                    // Suffix byte range: bytes=-N (last N bytes)
                    e_str.parse::<u64>().ok().filter(|&n| n > 0).map(|suffix| {
                        let start = total_size.saturating_sub(suffix);
                        (start, total_size - 1)
                    })
                } else if let Ok(start) = s_str.parse::<u64>() {
                    let end = if e_str.is_empty() {
                        total_size - 1
                    } else if let Ok(e) = e_str.parse::<u64>() {
                        e.min(total_size - 1)
                    } else {
                        total_size - 1
                    };
                    Some((start, end))
                } else {
                    None
                };

                let Some((start, end)) = parsed_bounds else {
                    let hdr = format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_size}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    return;
                };

                if start >= total_size || end < start {
                    let hdr = format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_size}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    return;
                }
                let chunk_len = end - start + 1;
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\n\
                     Content-Range: bytes {start}-{end}/{total_size}\r\n\
                     Accept-Ranges: bytes\r\n\
                     Content-Length: {chunk_len}\r\n\
                     Content-Type: {mime}\r\n\
                     Access-Control-Allow-Origin: *\r\n\
                     Connection: close\r\n\r\n"
                );
                if stream.write_all(hdr.as_bytes()).is_err() {
                    return;
                }
                if file.seek(SeekFrom::Start(start)).is_err() {
                    return;
                }
                let mut remaining = chunk_len;
                let mut buf = [0u8; 32768];
                while remaining > 0 {
                    let to_read = (remaining as usize).min(buf.len());
                    match file.read(&mut buf[..to_read]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).is_err() {
                                break;
                            }
                            remaining -= n as u64;
                        }
                    }
                }
                return;
            }
        }
    }

    let hdr = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Length: {total_size}\r\n\
         Content-Type: {mime}\r\n\
         Accept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Cache-Control: no-cache\r\n\
         Connection: close\r\n\r\n"
    );
    if stream.write_all(hdr.as_bytes()).is_err() {
        return;
    }
    let mut buf = [0u8; 32768];
    loop {
        match file.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
}

pub fn open_windows_folder_picker() -> Option<String> {
    let title: Vec<u16> = "Seleccioná tu carpeta local de sonidos, GIFs, videos y overlays"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr != RPC_E_CHANGED_MODE && hr.is_ok();
        let _com_guard = ComGuard(should_uninit);
        let bi = BROWSEINFOW {
            hwndOwner: HWND(0),
            pidlRoot: std::ptr::null_mut(),
            pszDisplayName: windows::core::PWSTR::null(),
            lpszTitle: PCWSTR(title.as_ptr()),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            lpfn: None,
            lParam: windows::Win32::Foundation::LPARAM(0),
            iImage: 0,
        };
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut path_buf = [0u16; 260];
        let ok = SHGetPathFromIDListW(pidl, &mut path_buf).as_bool();
        CoTaskMemFree(Some(pidl as *const _));

        if ok {
            let len = path_buf.iter().position(|&c| c == 0).unwrap_or(path_buf.len());
            let s = String::from_utf16_lossy(&path_buf[..len]);
            if !s.trim().is_empty() {
                return Some(s);
            }
        }
        None
    }
}

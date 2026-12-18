use flate2::read::DeflateDecoder;
use flate2::Crc;
use std::io::Read;

const MAX_ENTRIES: usize = 200;
const MAX_TOTAL_UNCOMPRESSED: usize = 20 * 1024 * 1024; // 20 MB

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| "Offset u16 inválido en ZIP".to_string())?;
    let slice = buf
        .get(off..end)
        .ok_or_else(|| "ZIP truncado leyendo u16".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| "Offset u32 inválido en ZIP".to_string())?;
    let slice = buf
        .get(off..end)
        .ok_or_else(|| "ZIP truncado leyendo u32".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Validates and normalizes an entry path from a ZIP archive, rejecting path traversal & invalid Windows names.
pub fn sanitize_rel_path(raw: &str) -> Result<String, String> {
    if raw.contains('\0') {
        return Err("Carácter NUL no permitido en ruta".to_string());
    }
    let replaced = raw.replace('\\', "/");
    let trimmed = replaced.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains(':') {
        return Err(format!("Ruta inválida en ZIP: {raw}"));
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("Ruta peligrosa (..) en ZIP: {raw}"));
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Err(format!("Segmento inválido en ruta: {raw}"));
        }
        if seg
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return Err(format!("Caracteres no permitidos en ruta: {raw}"));
        }
        if is_windows_reserved_name(seg) {
            return Err(format!("Nombre reservado de Windows en ruta: {raw}"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(format!("Ruta vacía en ZIP: {raw}"));
    }
    Ok(parts.join("/"))
}

/// Extracts all file entries from a standard ZIP archive (Stored=0 and Deflate=8).
pub fn extract_zip_entries(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if data.len() < 22 {
        return Err("El archivo ZIP está vacío o corrupto".to_string());
    }

    let search_start = data.len().saturating_sub(22 + 65535);
    let mut eocd_pos = None;
    for i in (search_start..=data.len() - 22).rev() {
        if data[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = read_u16_le(data, i + 20)? as usize;
            if i + 22 + comment_len == data.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "No se encontró cabecera EOCD en el ZIP".to_string())?;

    let entry_count = read_u16_le(data, eocd + 10)? as usize;
    let cd_offset = read_u32_le(data, eocd + 16)? as usize;

    if entry_count > MAX_ENTRIES {
        return Err(format!("El ZIP excede el máximo de {MAX_ENTRIES} archivos"));
    }

    let mut pos = cd_offset;
    let mut out = Vec::new();
    let mut total_bytes: usize = 0;

    for _ in 0..entry_count {
        let sig = read_u32_le(data, pos)?;
        if sig != 0x0201_4b50 {
            return Err("Cabecera Central Directory inválida en ZIP".to_string());
        }

        let flags = read_u16_le(data, pos + 8)?;
        if (flags & 0x0001) != 0 {
            return Err("No se admiten archivos ZIP cifrados con contraseña".to_string());
        }
        let compression = read_u16_le(data, pos + 10)?;
        let expected_crc = read_u32_le(data, pos + 16)?;
        let comp_size = read_u32_le(data, pos + 20)? as usize;
        let uncomp_size = read_u32_le(data, pos + 24)? as usize;
        let name_len = read_u16_le(data, pos + 28)? as usize;
        let extra_len = read_u16_le(data, pos + 30)? as usize;
        let comment_len = read_u16_le(data, pos + 32)? as usize;
        let local_offset = read_u32_le(data, pos + 42)? as usize;

        let name_start = pos
            .checked_add(46)
            .ok_or_else(|| "Offset de nombre inválido en ZIP".to_string())?;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| "Longitud de nombre inválida en ZIP".to_string())?;
        let name_bytes = data
            .get(name_start..name_end)
            .ok_or_else(|| "Nombre de archivo truncado en ZIP".to_string())?;
        let raw_name = String::from_utf8_lossy(name_bytes).to_string();

        pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| "Offset de directorio central inválido en ZIP".to_string())?;

        // Skip directory entries & macOS metadata junk
        if raw_name.ends_with('/')
            || raw_name.ends_with('\\')
            || raw_name.starts_with("__MACOSX/")
            || raw_name.ends_with("/.DS_Store")
            || raw_name == ".DS_Store"
        {
            continue;
        }

        let rel_path = sanitize_rel_path(&raw_name)?;

        if total_bytes.saturating_add(uncomp_size) > MAX_TOTAL_UNCOMPRESSED {
            return Err("El contenido del ZIP excede el límite de 20 MB".to_string());
        }

        let local_sig = read_u32_le(data, local_offset)?;
        if local_sig != 0x0403_4b50 {
            return Err("Cabecera local inválida en ZIP".to_string());
        }
        let l_name_len = read_u16_le(data, local_offset + 26)? as usize;
        let l_extra_len = read_u16_le(data, local_offset + 28)? as usize;
        let data_start = local_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(l_name_len))
            .and_then(|v| v.checked_add(l_extra_len))
            .ok_or_else(|| "Offset de datos locales inválido en ZIP".to_string())?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "Longitud de datos comprimidos inválida en ZIP".to_string())?;
        let compressed = data
            .get(data_start..data_end)
            .ok_or_else(|| "Datos comprimidos truncados en ZIP".to_string())?;

        let decompressed = match compression {
            0 => {
                if comp_size != uncomp_size || total_bytes.saturating_add(comp_size) > MAX_TOTAL_UNCOMPRESSED {
                    return Err(format!("Tamaño Stored inválido o mayor a 20 MB en {rel_path}"));
                }
                compressed.to_vec()
            }
            8 => {
                let mut decoder = DeflateDecoder::new(compressed);
                let mut buf = Vec::with_capacity(uncomp_size.min(1024 * 1024));
                decoder
                    .by_ref()
                    .take((MAX_TOTAL_UNCOMPRESSED - total_bytes + 1) as u64)
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("Error descomprimiendo {rel_path}: {e}"))?;
                buf
            }
            other => {
                return Err(format!(
                    "Método de compresión ZIP no soportado ({other}) en {rel_path}"
                ));
            }
        };

        total_bytes = total_bytes.saturating_add(decompressed.len());
        if total_bytes > MAX_TOTAL_UNCOMPRESSED {
            return Err("El contenido descomprimido excede el límite de 20 MB".to_string());
        }

        let mut crc = Crc::new();
        crc.update(&decompressed);
        if crc.sum() != expected_crc {
            return Err(format!("Archivo corrupto (CRC-32 no coincide) en {rel_path}"));
        }

        out.push((rel_path, decompressed));
    }

    Ok(out)
}

/// Builds a valid uncompressed (Stored) ZIP archive in memory.
pub fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for &(name, content) in files {
        let name_bytes = name.as_bytes();
        let mut crc = Crc::new();
        crc.update(content);
        let crc_val = crc.sum();
        let size = content.len() as u32;
        let local_offset = out.len() as u32;

        // Local File Header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 filenames
        out.extend_from_slice(&0u16.to_le_bytes()); // method: Stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0x5421u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc_val.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(content);

        // Central Directory File Header
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 filenames
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method: Stored
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0x5421u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&crc_val.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    let count = files.len() as u16;
    out.extend_from_slice(&central_dir);

    // End of Central Directory
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_stored_zip() {
        let zip = build_stored_zip(&[
            ("skin/skin.json", b"{\"name\":\"Demo\"}"),
            ("skin/style.css", b"body { color: red; }"),
        ]);
        let entries = extract_zip_entries(&zip).expect("extract should succeed");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, "skin/skin.json");
        assert_eq!(entries[1].1, b"body { color: red; }");
    }

    #[test]
    fn rejects_zip_slip_paths() {
        assert!(sanitize_rel_path("../evil.txt").is_err());
        assert!(sanitize_rel_path("a/../../b.txt").is_err());
        assert!(sanitize_rel_path("/abs/path").is_err());
        assert!(sanitize_rel_path("C:\\windows\\system32").is_err());
        assert_eq!(sanitize_rel_path("./my-skin/style.css").unwrap(), "my-skin/style.css");
    }
}

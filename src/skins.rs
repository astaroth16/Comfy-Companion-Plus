use crate::crypto_util::percent_encode;
use crate::zip_util::{build_stored_zip, extract_zip_entries, sanitize_rel_path};

const MAX_IMPORT_ENTRIES: usize = 200;
const MAX_IMPORT_BYTES: usize = 20 * 1024 * 1024;

fn encode_rel_url_path(rel: &str) -> String {
    rel.split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/")
}
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const BUILTIN_IDS: [&str; 11] = [
    "retrowave",
    "pixelart",
    "minimalist",
    "frutiger-aero",
    "vinyl-cassette",
    "cyber-sakura",
    "holo-prism",
    "arcade-crt",
    "kawaii-pastel",
    "tactical-mecha",
    "lofi-polaroid",
];

// Embedded base modular template
const BASE_TEMPLATE_HTML: &str = include_str!("../assets/skins/_base/template.html");
const BASE_LAYOUT_CSS: &str = include_str!("../assets/skins/_base/base-layout.css");
const BASE_WIDGET_JS: &str = include_str!("../assets/skins/_base/base-widget.js");

// Embedded built-in skins
const RW_JSON: &str = include_str!("../assets/skins/retrowave/skin.json");
const RW_CSS: &str = include_str!("../assets/skins/retrowave/style.css");
const RW_JS: &str = include_str!("../assets/skins/retrowave/skin.js");

const PX_JSON: &str = include_str!("../assets/skins/pixelart/skin.json");
const PX_CSS: &str = include_str!("../assets/skins/pixelart/style.css");
const PX_JS: &str = include_str!("../assets/skins/pixelart/skin.js");

const MN_JSON: &str = include_str!("../assets/skins/minimalist/skin.json");
const MN_CSS: &str = include_str!("../assets/skins/minimalist/style.css");
const MN_JS: &str = include_str!("../assets/skins/minimalist/skin.js");

const FA_JSON: &str = include_str!("../assets/skins/frutiger-aero/skin.json");
const FA_CSS: &str = include_str!("../assets/skins/frutiger-aero/style.css");
const FA_JS: &str = include_str!("../assets/skins/frutiger-aero/skin.js");

const VC_JSON: &str = include_str!("../assets/skins/vinyl-cassette/skin.json");
const VC_CSS: &str = include_str!("../assets/skins/vinyl-cassette/style.css");
const VC_JS: &str = include_str!("../assets/skins/vinyl-cassette/skin.js");

const CS_JSON: &str = include_str!("../assets/skins/cyber-sakura/skin.json");
const CS_CSS: &str = include_str!("../assets/skins/cyber-sakura/style.css");
const CS_JS: &str = include_str!("../assets/skins/cyber-sakura/skin.js");

const HP_JSON: &str = include_str!("../assets/skins/holo-prism/skin.json");
const HP_CSS: &str = include_str!("../assets/skins/holo-prism/style.css");
const HP_JS: &str = include_str!("../assets/skins/holo-prism/skin.js");

const AC_JSON: &str = include_str!("../assets/skins/arcade-crt/skin.json");
const AC_CSS: &str = include_str!("../assets/skins/arcade-crt/style.css");
const AC_JS: &str = include_str!("../assets/skins/arcade-crt/skin.js");

const KP_JSON: &str = include_str!("../assets/skins/kawaii-pastel/skin.json");
const KP_CSS: &str = include_str!("../assets/skins/kawaii-pastel/style.css");
const KP_JS: &str = include_str!("../assets/skins/kawaii-pastel/skin.js");

const TM_JSON: &str = include_str!("../assets/skins/tactical-mecha/skin.json");
const TM_CSS: &str = include_str!("../assets/skins/tactical-mecha/style.css");
const TM_JS: &str = include_str!("../assets/skins/tactical-mecha/skin.js");

const LP_JSON: &str = include_str!("../assets/skins/lofi-polaroid/skin.json");
const LP_CSS: &str = include_str!("../assets/skins/lofi-polaroid/style.css");
const LP_JS: &str = include_str!("../assets/skins/lofi-polaroid/skin.js");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinOptionChoice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinOptionDef {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub default: serde_json::Value,
    #[serde(default)]
    pub choices: Vec<SkinOptionChoice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SkinManifest {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub description: String,
    pub template: String,
    pub style: String,
    pub script: Option<String>,
    pub entry_html: Option<String>,
    pub recommended_width: u32,
    pub recommended_height: u32,
    pub tags: Vec<String>,
    pub options: Vec<SkinOptionDef>,
    pub builtin: bool,
}

impl Default for SkinManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Skin Personalizada".to_string(),
            author: "Comunidad".to_string(),
            version: "1.0.0".to_string(),
            description: String::new(),
            template: "modular".to_string(),
            style: "style.css".to_string(),
            script: None,
            entry_html: None,
            recommended_width: 480,
            recommended_height: 150,
            tags: Vec::new(),
            options: Vec::new(),
            builtin: false,
        }
    }
}

pub fn is_builtin_id(id: &str) -> bool {
    BUILTIN_IDS.contains(&id)
}

pub fn sanitize_skin_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if (ch == ' ' || ch == '.') && !out.ends_with('-') {
            out.push('-');
        }
    }
    let cleaned = out.trim_matches(&['-', '_'][..]).to_string();
    if raw.trim().eq_ignore_ascii_case("_base") || cleaned.is_empty() {
        "custom-skin".to_string()
    } else {
        cleaned
    }
}

fn write_embedded_file(path: &Path, content: &str, force: bool) -> Result<(), String> {
    if !force && path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Error creando carpeta {}: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("Error escribiendo {}: {e}", path.display()))
}

fn skin_manifest_version(raw: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v.get("version").and_then(|x| x.as_str()).map(|s| s.to_string()))
}

/// Ensures `_base` and the 6 built-in skins exist on disk inside `skins_dir`.
pub fn ensure_default_skins(skins_dir: &Path, force_overwrite: bool) -> Result<(), String> {
    fs::create_dir_all(skins_dir)
        .map_err(|e| format!("No se pudo crear carpeta skins/: {e}"))?;

    let builtin_manifests: [(&str, &str); 11] = [
        ("retrowave", RW_JSON),
        ("pixelart", PX_JSON),
        ("minimalist", MN_JSON),
        ("frutiger-aero", FA_JSON),
        ("vinyl-cassette", VC_JSON),
        ("cyber-sakura", CS_JSON),
        ("holo-prism", HP_JSON),
        ("arcade-crt", AC_JSON),
        ("kawaii-pastel", KP_JSON),
        ("tactical-mecha", TM_JSON),
        ("lofi-polaroid", LP_JSON),
    ];

    let mut outdated_builtins: HashSet<&str> = HashSet::new();
    for (id, embedded_json) in builtin_manifests {
        let disk_manifest = skins_dir.join(id).join("skin.json");
        if disk_manifest.is_file() {
            let disk_ver = fs::read_to_string(&disk_manifest)
                .ok()
                .and_then(|s| skin_manifest_version(&s));
            let emb_ver = skin_manifest_version(embedded_json);
            if disk_ver != emb_ver {
                outdated_builtins.insert(id);
            }
        }
    }

    let files: [(&str, &str); 36] = [
        ("_base/template.html", BASE_TEMPLATE_HTML),
        ("_base/base-layout.css", BASE_LAYOUT_CSS),
        ("_base/base-widget.js", BASE_WIDGET_JS),
        ("retrowave/skin.json", RW_JSON),
        ("retrowave/style.css", RW_CSS),
        ("retrowave/skin.js", RW_JS),
        ("pixelart/skin.json", PX_JSON),
        ("pixelart/style.css", PX_CSS),
        ("pixelart/skin.js", PX_JS),
        ("minimalist/skin.json", MN_JSON),
        ("minimalist/style.css", MN_CSS),
        ("minimalist/skin.js", MN_JS),
        ("frutiger-aero/skin.json", FA_JSON),
        ("frutiger-aero/style.css", FA_CSS),
        ("frutiger-aero/skin.js", FA_JS),
        ("vinyl-cassette/skin.json", VC_JSON),
        ("vinyl-cassette/style.css", VC_CSS),
        ("vinyl-cassette/skin.js", VC_JS),
        ("cyber-sakura/skin.json", CS_JSON),
        ("cyber-sakura/style.css", CS_CSS),
        ("cyber-sakura/skin.js", CS_JS),
        ("holo-prism/skin.json", HP_JSON),
        ("holo-prism/style.css", HP_CSS),
        ("holo-prism/skin.js", HP_JS),
        ("arcade-crt/skin.json", AC_JSON),
        ("arcade-crt/style.css", AC_CSS),
        ("arcade-crt/skin.js", AC_JS),
        ("kawaii-pastel/skin.json", KP_JSON),
        ("kawaii-pastel/style.css", KP_CSS),
        ("kawaii-pastel/skin.js", KP_JS),
        ("tactical-mecha/skin.json", TM_JSON),
        ("tactical-mecha/style.css", TM_CSS),
        ("tactical-mecha/skin.js", TM_JS),
        ("lofi-polaroid/skin.json", LP_JSON),
        ("lofi-polaroid/style.css", LP_CSS),
        ("lofi-polaroid/skin.js", LP_JS),
    ];

    for (rel, body) in files {
        let skin_folder = rel.split('/').next().unwrap_or("");
        let should_force =
            force_overwrite || rel.starts_with("_base/") || outdated_builtins.contains(skin_folder);
        write_embedded_file(&skins_dir.join(rel), body, should_force)?;
    }

    Ok(())
}

/// Scans `skins_dir` for all valid skins (with `skin.json`), returning built-ins first.
pub fn scan_skins(skins_dir: &Path) -> Vec<SkinManifest> {
    let mut skins = Vec::new();
    let Ok(entries) = fs::read_dir(skins_dir) else {
        return skins;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if dir_name.starts_with('_') || dir_name.starts_with('.') {
            continue;
        }
        let safe_id = sanitize_skin_id(&dir_name);
        if dir_name != safe_id {
            continue;
        }

        let manifest_path = path.join("skin.json");
        if !manifest_path.is_file() {
            continue;
        }

        if let Ok(raw) = fs::read_to_string(&manifest_path) {
            if let Ok(mut manifest) = serde_json::from_str::<SkinManifest>(&raw) {
                manifest.id = safe_id;
                if manifest.name.trim().is_empty() {
                    manifest.name = manifest.id.clone();
                }
                manifest.builtin = is_builtin_id(&manifest.id);
                skins.push(manifest);
            }
        }
    }

    skins.sort_by(|a, b| {
        let rank = |id: &str| match id {
            "retrowave" => 0,
            "pixelart" => 1,
            "minimalist" => 2,
            "frutiger-aero" => 3,
            "vinyl-cassette" => 4,
            "cyber-sakura" => 5,
            "holo-prism" => 6,
            "arcade-crt" => 7,
            "kawaii-pastel" => 8,
            "tactical-mecha" => 9,
            "lofi-polaroid" => 10,
            _ => 11,
        };
        rank(&a.id)
            .cmp(&rank(&b.id))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    skins
}

/// Renders the final HTML for `/widget` using either `_base/template.html` or a skin's `entry_html`.
pub fn render_widget_html(skins_dir: &Path, skin_id: &str) -> Result<String, String> {
    let safe_id = sanitize_skin_id(skin_id);
    let skin_dir = skins_dir.join(&safe_id);
    let manifest_path = skin_dir.join("skin.json");

    let manifest = if manifest_path.is_file() {
        let raw = fs::read_to_string(&manifest_path)
            .map_err(|e| format!("Error leyendo skin.json de {safe_id}: {e}"))?;
        serde_json::from_str::<SkinManifest>(&raw)
            .map_err(|e| format!("skin.json inválido en {safe_id}: {e}"))?
    } else {
        return Err(format!("La skin '{safe_id}' no existe"));
    };

    if manifest.template == "custom" {
        if let Some(entry_html) = &manifest.entry_html {
            let rel = sanitize_rel_path(entry_html)?;
            let custom_path = skin_dir.join(rel);
            if custom_path.is_file() {
                return fs::read_to_string(&custom_path)
                    .map_err(|e| format!("Error leyendo HTML personalizado: {e}"));
            }
        }
    }

    let base_html = fs::read_to_string(skins_dir.join("_base").join("template.html"))
        .unwrap_or_else(|_| BASE_TEMPLATE_HTML.to_string());

    let css_rel = sanitize_rel_path(&manifest.style).unwrap_or_else(|_| "style.css".to_string());
    let css_url = encode_rel_url_path(&css_rel);
    let css_tag = format!(r#"<link rel="stylesheet" href="/skins/{safe_id}/{css_url}" />"#);

    let js_tag = match &manifest.script {
        Some(s) if !s.trim().is_empty() => {
            if let Ok(js_rel) = sanitize_rel_path(s) {
                if skin_dir.join(&js_rel).is_file() {
                    let js_url = encode_rel_url_path(&js_rel);
                    format!(r#"<script src="/skins/{safe_id}/{js_url}"></script>"#)
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };

    Ok(base_html
        .replace("{{SKIN_ID}}", &safe_id)
        .replace("{{SKIN_CSS_LINK}}", &css_tag)
        .replace("{{SKIN_JS_TAG}}", &js_tag))
}

/// Imports a skin from extracted `(rel_path, bytes)` entries (used by both ZIP & folder uploads).
pub fn import_skin_from_entries(
    skins_dir: &Path,
    mut entries: Vec<(String, Vec<u8>)>,
) -> Result<SkinManifest, String> {
    if entries.is_empty() {
        return Err("No se encontraron archivos en la skin".to_string());
    }
    if entries.len() > MAX_IMPORT_ENTRIES {
        return Err(format!("La skin excede el máximo de {MAX_IMPORT_ENTRIES} archivos"));
    }

    // Normalize relative paths and skip macOS junk files
    let mut normalized = Vec::with_capacity(entries.len());
    let mut total_bytes = 0usize;
    for (p, bytes) in entries.drain(..) {
        let rel = sanitize_rel_path(&p)?;
        if rel.starts_with("__MACOSX/") || rel.ends_with("/.DS_Store") || rel == ".DS_Store" {
            continue;
        }
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_IMPORT_BYTES {
            return Err("La skin excede el límite de 20 MB".to_string());
        }
        normalized.push((rel, bytes));
    }
    if normalized.is_empty() {
        return Err("No se encontraron archivos válidos en la skin".to_string());
    }

    // If all files share a single top-level directory and skin.json is inside it, strip that prefix
    let has_root_manifest = normalized.iter().any(|(p, _)| p == "skin.json");
    if !has_root_manifest {
        let first_segments: HashSet<String> = normalized
            .iter()
            .filter_map(|(p, _)| p.split('/').next().map(|s| s.to_string()))
            .collect();
        if first_segments.len() == 1 {
            let prefix = format!("{}/", first_segments.into_iter().next().unwrap());
            normalized = normalized
                .into_iter()
                .filter_map(|(p, b)| p.strip_prefix(&prefix).map(|rest| (rest.to_string(), b)))
                .collect();
        }
    }

    let manifest_bytes = normalized
        .iter()
        .find(|(p, _)| p == "skin.json")
        .map(|(_, b)| b.clone())
        .ok_or_else(|| "La skin debe incluir un archivo 'skin.json' en su raíz".to_string())?;

    let mut manifest: SkinManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("'skin.json' tiene formato JSON inválido: {e}"))?;

    let candidate_id = if !manifest.id.trim().is_empty() {
        manifest.id.clone()
    } else {
        manifest.name.clone()
    };
    let mut final_id = sanitize_skin_id(&candidate_id);

    if is_builtin_id(&final_id) {
        final_id = format!("{final_id}-custom");
    }
    manifest.id = final_id.clone();
    manifest.builtin = false;
    if manifest.name.trim().is_empty() {
        manifest.name = final_id.clone();
    }

    let dest_dir = skins_dir.join(&final_id);
    let staging_dir = skins_dir.join(format!(".staging-{final_id}-{}", std::process::id()));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("No se pudo crear carpeta temporal de skin: {e}"))?;

    for (rel, data) in &normalized {
        if rel == "skin.json" {
            continue;
        }
        let target: PathBuf = staging_dir.join(rel);
        if let Some(parent) = target.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(format!("Error creando subcarpeta en skin: {e}"));
            }
        }
        if let Err(e) = fs::write(&target, data) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(format!("Error escribiendo archivo '{rel}': {e}"));
        }
    }

    let normalized_manifest = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("Error serializando skin.json: {e}"))?;
    if let Err(e) = fs::write(staging_dir.join("skin.json"), normalized_manifest) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(format!("Error guardando skin.json: {e}"));
    }

    if dest_dir.exists() {
        fs::remove_dir_all(&dest_dir).map_err(|e| {
            let _ = fs::remove_dir_all(&staging_dir);
            format!("No se pudo reemplazar la skin existente '{final_id}': {e}")
        })?;
    }
    if let Err(e) = fs::rename(&staging_dir, &dest_dir) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(format!("No se pudo activar la skin '{final_id}': {e}"));
    }

    Ok(manifest)
}

pub fn import_skin_from_zip(skins_dir: &Path, zip_bytes: &[u8]) -> Result<SkinManifest, String> {
    let entries = extract_zip_entries(zip_bytes)?;
    import_skin_from_entries(skins_dir, entries)
}

pub fn delete_custom_skin(skins_dir: &Path, skin_id: &str) -> Result<(), String> {
    let safe_id = sanitize_skin_id(skin_id);
    if is_builtin_id(&safe_id) || safe_id == "_base" {
        return Err("No se pueden eliminar las skins integradas de fábrica".to_string());
    }
    let dir = skins_dir.join(&safe_id);
    if !dir.is_dir() {
        return Err(format!("No existe la skin '{safe_id}'"));
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("No se pudo eliminar '{safe_id}': {e}"))?;
    Ok(())
}

/// Generates a starter modular custom skin ZIP users can download and customize.
pub fn build_starter_template_zip() -> Vec<u8> {
    let skin_json = br##"{
  "id": "mi-skin-custom",
  "name": "Mi Skin Custom",
  "author": "Tu Nombre",
  "version": "1.0.0",
  "description": "Plantilla modular lista para personalizar colores, fuentes y animaciones.",
  "template": "modular",
  "style": "style.css",
  "script": "skin.js",
  "recommended_width": 480,
  "recommended_height": 150,
  "tags": ["custom", "plantilla"],
  "options": [
    {
      "key": "accentColor",
      "label": "Color principal",
      "type": "color",
      "default": "#22d3ee"
    },
    {
      "key": "showEqualizer",
      "label": "Mostrar ecualizador",
      "type": "boolean",
      "default": true
    }
  ]
}
"##;

    let style_css = br#"/* Plantilla modular de NowBar */
.nb-widget[data-skin="mi-skin-custom"] {
  --my-accent: var(--opt-accentColor, #22d3ee);
  font-family: "Segoe UI", sans-serif;
  padding: 8px;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-card {
  border-radius: 16px;
  background: linear-gradient(135deg, rgba(17, 24, 39, 0.92), rgba(30, 41, 59, 0.9));
  border: 1.5px solid var(--my-accent);
  box-shadow: 0 10px 24px rgba(0, 0, 0, 0.35);
}

.nb-widget[data-skin="mi-skin-custom"] .nb-artwork-wrap {
  width: 96px;
  height: 96px;
  border-radius: 12px;
  background: #0f172a;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-source-badge {
  font-size: 10px;
  font-weight: 700;
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--my-accent);
  color: #082f49;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-status-label {
  font-size: 10px;
  color: rgba(226, 232, 240, 0.7);
}

.nb-widget[data-skin="mi-skin-custom"][data-opt-showequalizer="false"] .nb-visualizer {
  display: none;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-visualizer span {
  background: var(--my-accent);
  border-radius: 2px;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-title {
  font-size: 18px;
  font-weight: 700;
  color: #f8fafc;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-artist {
  font-size: 13px;
  color: #cbd5e1;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-album {
  font-size: 11px;
  color: #94a3b8;
}

.nb-widget[data-skin="mi-skin-custom"] .nb-progress-track {
  height: 5px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.14);
}

.nb-widget[data-skin="mi-skin-custom"] .nb-progress-fill {
  border-radius: 999px;
  background: var(--my-accent);
}

.nb-widget[data-skin="mi-skin-custom"] .nb-time-row {
  font-size: 11px;
  color: #94a3b8;
}
"#;

    let skin_js = br#"(function () {
  "use strict";
  let bars = [];
  let playing = false;
  let t = 0;

  function loop() {
    t += 0.12;
    for (let i = 0; i < bars.length; i++) {
      bars[i].style.height = playing ? Math.round(25 + 70 * Math.abs(Math.sin(t + i * 0.6))) + "%" : "20%";
    }
    requestAnimationFrame(loop);
  }

  window.NowBarSkin = {
    onInit(ctx) {
      if (ctx.slots.visualizer) {
        bars = Array.from(ctx.slots.visualizer.querySelectorAll("span"));
      }
      requestAnimationFrame(loop);
    },
    onState(payload) {
      playing = Boolean(payload && payload.media && payload.media.status === "playing");
    },
  };
})();
"#;

    let readme = r#"Plantilla de Skin Modular para NowBar
====================================
1. Edita 'skin.json' para cambiar el 'id', 'name', dimensiones y opciones.
2. Personaliza 'style.css' usando los selectores [data-slot="..."] y variables CSS (--album-color, --opt-*).
3. Comprime esta carpeta en .zip y cárgala desde el Panel de Control de NowBar.
"#
    .as_bytes();

    build_stored_zip(&[
        ("mi-skin-custom/skin.json", skin_json),
        ("mi-skin-custom/style.css", style_css),
        ("mi-skin-custom/skin.js", skin_js),
        ("mi-skin-custom/LEEME.txt", readme),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("nowbar_test_{name}_{nanos}"))
    }

    #[test]
    fn provisions_scans_and_imports_skins() {
        let dir = temp_test_dir("skins");
        ensure_default_skins(&dir, true).unwrap();

        let skins = scan_skins(&dir);
        let ids: Vec<&str> = skins.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "retrowave",
                "pixelart",
                "minimalist",
                "frutiger-aero",
                "vinyl-cassette",
                "cyber-sakura",
                "holo-prism",
                "arcade-crt",
                "kawaii-pastel",
                "tactical-mecha",
                "lofi-polaroid"
            ]
        );

        let html = render_widget_html(&dir, "retrowave").unwrap();
        assert!(html.contains("/skins/retrowave/style.css"));
        assert!(html.contains("/skins/_base/base-widget.js"));

        let aero_html = render_widget_html(&dir, "frutiger-aero").unwrap();
        assert!(aero_html.contains("/skins/frutiger-aero/style.css"));

        let vc_html = render_widget_html(&dir, "vinyl-cassette").unwrap();
        assert!(vc_html.contains("/skins/vinyl-cassette/style.css"));

        let cs_html = render_widget_html(&dir, "cyber-sakura").unwrap();
        assert!(cs_html.contains("/skins/cyber-sakura/style.css"));

        let starter = build_starter_template_zip();
        let imported = import_skin_from_zip(&dir, &starter).unwrap();
        assert_eq!(imported.id, "mi-skin-custom");
        assert!(!imported.builtin);

        assert!(delete_custom_skin(&dir, "retrowave").is_err());
        delete_custom_skin(&dir, "mi-skin-custom").unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}

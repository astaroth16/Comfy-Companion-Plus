# ComfyGamers Companion v3.1 (Standalone Portable - Rust)

Aplicación **100% local, portable y autónoma** escrita en Rust (~1.9 MB) que unifica en un solo ejecutable sin dependencias externas:

- **Integración con OBS Studio (WebSocket v5 puerto 4455)**: Cambio de escenas en vivo y configuración automática (1-clic) de Browser Sources con respaldo y restauración.
- **Twitch en tiempo real (IRC + EventSub + Helix API)**: Chat en vivo con emotes de **Twitch, 7TV, BetterTTV y FrankerFaceZ**, **Combo de Emotes**, editor completo de **Información del Stream** (título, categoría, etiquetas, idioma, descriptores CCL, contenido de marca y presets), moderación rápida y marcadores.
- **Alertas totalmente personalizables**: **17 animaciones de entrada**, **12 estilos de borde** y **10 efectos animados de borde**, editor de medios (GIF/imagen/video MP4/WebM) con **14 efectos continuos**, filtros/transformación, audio local o URL en la nube y TTS configurable.
- **Overlay Marco 1080p y Píldoras Último Follow / Sub**: Bordes, efectos animados, tipografías configurables y CSS global personalizado.
- **Soundboard con comandos de chat (`!gg`, `!hype`, etc.)**: Carpetas locales vinculadas, subida de archivos y efectos sintetizados integrados.
- **Widget de Música universal (NowBar SMTC integrado)**: Captura nativa de Windows SMTC + audio loopback WASAPI bajo demanda, **10 visualizadores Canvas**, efectos globales (borde reactivo al beat, carátula, transición de pista, barra de progreso y opacidad), **formatos verticales `2:3` y `9:16`** (`?skin=<id>&aspect=vertical-2x3` o `vertical-9x16`) y **11 skins modulares (`v2.1.0`)**: `retrowave`, `pixelart`, `minimalist`, `frutiger-aero`, `vinyl-cassette`, `cyber-sakura`, `holo-prism`, `arcade-crt`, `kawaii-pastel`, `tactical-mecha` y `lofi-polaroid` + importación `.zip`/carpeta.
- **Comunidad & Juegos integrados**: **Ruleta personalizable** (puntos del canal Twitch o `!ruleta`, modo **solo ruleta con fondo transparente**), **Lotería / Sorteo** (`!participar`, importación desde chat activo o Helix, multiplicadores Sub/VIP y exclusión de bots), **Combos de emotes, Top Palabras y contadores clave**, y moneda local (`ComfyCoins`).
- **Dashboard personalizable**: 4 skins de interfaz (`Pixel Art`, `Minimalista`, `Frutiger Aero`, `Retrowave`) × 12 paletas de color y zona de configuración privada separada.

## Cómo usar la versión portable (Windows)

1. Descargá el `.zip` desde **GitHub Releases** y descomprimilo en una carpeta.
2. Ejecutá `comfy-companion.exe` (o `Iniciar_ComfyCompanion.bat`).
3. Se abrirá el **Panel de Control** en `http://127.0.0.1:3800` y quedará un icono en la bandeja del sistema junto al reloj de Windows.

## URLs para Fuentes de Navegador en OBS

- **Panel / Dashboard:** `http://127.0.0.1:3800/`
- **Chat Twitch (`500x800`):** `http://127.0.0.1:3800/widgets/chat.html`
- **Alertas + Soundboard (`800x450`):** `http://127.0.0.1:3800/widgets/alerts.html`
- **Soundboard Dedicado (`600x400`):** `http://127.0.0.1:3800/widgets/soundboard.html`
- **Combo de Emotes (`600x400`):** `http://127.0.0.1:3800/widgets/emote-combo.html`
- **Música en Vivo NowBar (Skins Modulares):** `http://127.0.0.1:3800/widget` (vertical ejemplo: `http://127.0.0.1:3800/widget?skin=holo-prism&aspect=vertical-9x16`)
- **Ruleta de la Comunidad (`460x460`):** `http://127.0.0.1:3800/widgets/wheel.html` (solo ruleta transparente: `?transparent=1`)
- **Lotería / Sorteo (`520x260`):** `http://127.0.0.1:3800/widgets/giveaway.html`
- **Combos, Emotes & Palabras (`700x220`):** `http://127.0.0.1:3800/widgets/chat-stats.html`
- **Último Seguidor (`190x45`):** `http://127.0.0.1:3800/widgets/last-follow.html`
- **Último Suscriptor (`190x45`):** `http://127.0.0.1:3800/widgets/last-sub.html`
- **Overlay Marco Personalizado (`1920x1080`):** `http://127.0.0.1:3800/widgets/custom-overlay.html`

## Compilar desde el código fuente

Requisitos: **Rust (MSVC x64 en Windows)** con `cargo`.

```powershell
cargo test
cargo build --release
```

El binario compilado se genera en `target/release/comfy-companion.exe`.

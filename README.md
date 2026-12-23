<div align="center">
  <img src="assets/app_icon.png" alt="Comfy Companion Plus Icon" width="96" height="96" />
  <h1>Comfy Companion Plus <code>v3.2.0</code></h1>
  <p><strong>App de escritorio standalone y multiplataforma en un solo ejecutable para Twitch, Kick y YouTube Live</strong></p>
  <p>
    <a href="https://github.com/astaroth16/comfy-companion/releases"><strong>Descargar Release para Windows (Portable .zip / .exe)</strong></a>
  </p>
</div>

Aplicación **100% local, portable y autónoma** escrita en Rust que abre en su propia **ventana nativa de Windows (WebView2)** —sin depender del navegador— y unifica en un solo ejecutable:

- **Ventana Nativa Standalone (`WebView2` embebido)**:
  - Interfaz de escritorio oscura con icono propio, minimizado a la bandeja del sistema al cerrar (`--no-tray` para cerrar del todo) y enfoque automático si volvés a abrir el `.exe`.
  - **OAuth automático en navegador del sistema**: al iniciar sesión en Twitch, Kick o Google/YouTube, la autorización se abre en tu navegador predeterminado (Google bloquea WebViews embebidos), sincroniza el estado en tiempo real vía WebSocket y vuelve a traer al frente la ventana de la app.
  - **Respaldo automático y modo legado**: si el equipo no tiene Microsoft Edge WebView2 Runtime, abre automáticamente el navegador predeterminado; también podés forzar el modo clásico con `--browser` (o `--no-browser` para solo servidor).
- **Soporte Multiplataforma (`Twitch`, `Kick` y `YouTube Live`)**:
  - **Twitch (IRC + EventSub + Helix API)**: Chat en vivo con emotes de **Twitch, 7TV, BetterTTV y FrankerFaceZ**, **Combo de Emotes**, editor completo de **Información del Stream** (título, categoría, etiquetas, idioma, descriptores CCL, contenido de marca y presets), moderación rápida y marcadores. Se puede activar/desactivar desde Configuración.
  - **Kick (Realtime Centrifugo/Pusher + OAuth 2.1 PKCE + API v1/v2)**: Conexión pública automática por slug (con negociación dinámica Centrifugo + respaldo Pusher y caché local de IDs), emotes nativos `[emote:id:name]` + 7TV de Kick, alertas (subs, resubs, giftsubs, hosts/raids, KICKs, canjes, follows), envío de chat, edición de título/categoría/tags y moderación. Redirect URL para app OAuth: `http://localhost:3800/auth/kick/callback`.
  - **YouTube Live (Dual: Público Zero-Quota Innertube + Data API v3 / Google OAuth 2.0 PKCE)**: Lectura pública sin cuota por `@handle`, Channel ID o URL de directo (chat con emojis personalizados, Super Chats, Super Stickers, Membresías y regalos de membresía), o modo API / OAuth para enviar mensajes (límite 200 caracteres), editar título/descripción/categoría/privacidad/tags y recibir alertas de nuevos suscriptores públicos. Redirect URL para Google OAuth: `http://127.0.0.1:3800/auth/youtube/callback`.
- **Integración con OBS Studio (WebSocket v5 puerto 4455)**: Cambio de escenas en vivo y configuración automática (1-clic) de Browser Sources con respaldo y restauración (mapea `Chat Twitch`, `Chat Multicanal` y `Chat`).
- **Alertas totalmente personalizables**: **17 animaciones de entrada**, **12 estilos de borde** y **10 efectos animados de borde**, insignia opcional de plataforma, variables `{amount}` y `{platform}`, editor de medios (GIF/imagen/video MP4/WebM) con **14 efectos continuos**, filtros/transformación, audio local o URL en la nube y TTS configurable.
- **Overlay Marco 1080p y Píldoras Último Follow / Sub**: Bordes, efectos animados, tipografías configurables y CSS global personalizado.
- **Soundboard con comandos de chat (`!gg`, `!hype`, etc.)**: Activación multiplataforma desde Twitch, Kick y YouTube, carpetas locales vinculadas, subida de archivos y efectos sintetizados integrados.
- **Widget de Música universal (NowBar SMTC integrado)**: Captura nativa de Windows SMTC + audio loopback WASAPI bajo demanda, **10 visualizadores Canvas**, efectos globales, **formatos verticales `2:3` y `9:16`** y **11 skins modulares (`v2.1.0`)**.
- **Comunidad & Juegos unificados**: **Ruleta personalizable** (canjes Twitch/Kick o `!ruleta`), **Lotería / Sorteo** (`!participar` desde todas las plataformas con etiquetas `[TW]`/`[KICK]`/`[YT]`), **Combos de emotes, Top Palabras y contadores clave**, y moneda local (`ComfyCoins`) compartida.
- **Dashboard personalizable**: 4 skins de interfaz (`Pixel Art`, `Minimalista`, `Frutiger Aero`, `Retrowave`) × 12 paletas de color y zona de configuración privada separada.

## Capturas de Pantalla (Demostración)

### Widgets OBS en Vivo (Chat Multicanal, Alertas, NowBar, Ruleta, Sorteo y Contadores)
![Widgets OBS en Vivo](docs/screenshots/widgets-showcase.png)

### Panel de Control en Vivo & OBS
![Control en Vivo y OBS](docs/screenshots/dashboard-live.png)

### Editor de Alertas y Overlays
![Editor de Alertas y Overlays](docs/screenshots/dashboard-editor.png)

### Comunidad & Juegos (Ruleta y Sorteo Multiplataforma)
![Comunidad y Juegos](docs/screenshots/dashboard-community.png)

### Configuración Privada (OBS + Twitch + Kick + YouTube)
![Configuración Privada](docs/screenshots/dashboard-settings.png)

> *Nota: las capturas fueron generadas con datos locales de demostración para mostrar la interfaz y los widgets en funcionamiento.*

## Cómo usar la versión portable (Windows)

1. Descargá `ComfyCompanionPlus-v3.2.0-Windows-Portable.zip` (o el ejecutable `comfy-companion.exe`) desde [**GitHub Releases**](https://github.com/astaroth16/comfy-companion/releases) y descomprimilo en una carpeta.
2. Ejecutá `comfy-companion.exe`.
3. Se abrirá la **ventana nativa de Comfy Companion Plus** (sin necesitar navegador externo) y quedará su icono en la bandeja del sistema junto al reloj de Windows. Al cerrar la ventana se minimiza a la bandeja para que los widgets de OBS sigan activos; para cerrar completamente usá **clic derecho en la bandeja → Salir**.

### Opciones de línea de comandos

- `--browser`: abre el panel en tu navegador web en vez de la ventana nativa WebView2.
- `--no-browser`: inicia solo el servidor local en segundo plano (sin ventana ni navegador).
- `--no-tray`: desactiva el icono de bandeja del sistema (cerrar la ventana finaliza la app).
- `--port <N>`: cambia el puerto HTTP local (por defecto `3800`).
- `--portable-dir <ruta>`: define otra carpeta base para `data/` y `skins/`.

## Windows SmartScreen y firma digital

El ejecutable incluye manifiesto de Windows (`asInvoker`, Win10/11, `PerMonitorV2`), metadatos de versión `3.2.0`, licencia MIT y checksums SHA-256 en cada release. Como todavía no cuenta con firma Authenticode comercial, SmartScreen puede mostrar un aviso en las primeras descargas. Consultá la guía completa de opciones (Microsoft Store MSIX, SignPath Foundation gratis, Certum Open Source SimplySign, etc.) en [`docs/code-signing.md`](docs/code-signing.md).

## URLs para Fuentes de Navegador en OBS

Los widgets principales aceptan filtro opcional `?platform=twitch`, `?platform=kick`, `?platform=youtube` o listas separadas por comas (ej. `?platform=twitch,kick`). Sin parámetro muestran todas las plataformas.

- **Panel / Dashboard:** `http://127.0.0.1:3800/`
- **Chat Multicanal (`500x800`):** `http://127.0.0.1:3800/widgets/chat.html` (opcional `?platform=twitch|kick|youtube`)
- **Alertas + Soundboard (`800x450`):** `http://127.0.0.1:3800/widgets/alerts.html` (opcional `?filter=...&platform=...`)
- **Soundboard Dedicado (`600x400`):** `http://127.0.0.1:3800/widgets/soundboard.html`
- **Combo de Emotes (`600x400`):** `http://127.0.0.1:3800/widgets/emote-combo.html`
- **Música en Vivo NowBar (Skins Modulares):** `http://127.0.0.1:3800/widget` (vertical ejemplo: `http://127.0.0.1:3800/widget?skin=holo-prism&aspect=vertical-9x16`)
- **Ruleta de la Comunidad (`460x460`):** `http://127.0.0.1:3800/widgets/wheel.html` (solo ruleta transparente: `?transparent=1`)
- **Lotería / Sorteo (`520x260`):** `http://127.0.0.1:3800/widgets/giveaway.html`
- **Combos, Emotes & Palabras (`700x220`):** `http://127.0.0.1:3800/widgets/chat-stats.html`
- **Último Seguidor (`190x45`):** `http://127.0.0.1:3800/widgets/last-follow.html` (opcional `?platform=twitch|kick|youtube`)
- **Último Suscriptor (`190x45`):** `http://127.0.0.1:3800/widgets/last-sub.html` (opcional `?platform=twitch|kick|youtube`)
- **Overlay Marco Personalizado (`1920x1080`):** `http://127.0.0.1:3800/widgets/custom-overlay.html`

## Notas de configuración rápida (Kick y YouTube)

- **Kick Login 1-Clic (Cloudflare Workers gratis):** Podés desplegar el broker stateless incluido en [`auth-broker/`](auth-broker/README.md) (`$0/mes`, 100.000 req/día, sin base de datos ni secretos en el `.exe`). Configurá la URL resultante en **Configuración → Kick → Opción 1** o como variable `COMFY_KICK_BROKER_URL` en GitHub Actions para incluirla de fábrica en los releases.
- **Kick OAuth con App propia (avanzado):** Si preferís no usar broker, configurá en Kick Developers exactamente `http://localhost:3800/auth/kick/callback` (usando `localhost`, no `127.0.0.1`). Para solo leer chat, emotes y alertas públicas no hace falta OAuth.
- **YouTube OAuth 2.0 PKCE:** Configurá en Google Cloud Console `http://127.0.0.1:3800/auth/youtube/callback` con **YouTube Data API v3** habilitada. Si solo querés leer chat y Super Chats públicos sin consumir cuota de API, dejá el modo en `public` o `auto` sin API Key/OAuth y cargá tu `@handle` o URL del directo.

## Compilar desde el código fuente

Requisitos: **Rust** (`cargo`, target `x86_64-pc-windows-msvc` en Windows o `x86_64-pc-windows-gnu` para compilación cruzada). En Windows MSVC, `WebView2LoaderStatic.lib` se enlaza estáticamente dentro de un único `.exe` portable.

```powershell
cargo test
cargo build --release
```

El binario compilado se genera en `target/release/comfy-companion.exe`.

## Licencia

Distribuido bajo licencia [MIT](LICENSE).

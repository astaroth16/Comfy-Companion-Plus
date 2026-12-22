# Auth Broker OAuth 2.1 para Kick (Cloudflare Workers Gratis)

Este micro-servicio **stateless y sin base de datos** permite que cualquier usuario de **Comfy Companion Plus** inicie sesión en **Kick** con **1 clic** (sin crear su propia App en Kick Developers, sin copiar Client ID / Secret y con renovación automática cada 2 horas).

- **Costo:** **\$0/mes** en el plan gratuito de Cloudflare Workers (100.000 req/día, sin tarjeta de crédito).
- **Privacidad:** el Worker **no guarda** tokens, usuarios ni logs; solo inyecta `KICK_CLIENT_ID` y `KICK_CLIENT_SECRET` al hablar con `https://id.kick.com/oauth/token` y redirige únicamente a `http://127.0.0.1:<puerto>` o `http://localhost:<puerto>`.
- **Seguridad extra:** codifica `127.0.0.1` como `ip` en el `state` para evitar el bug de NextJS en `id.kick.com`, valida `code_challenge` PKCE, filtra los *scopes* (excluyendo `streamkey:read`) y rechaza `client_credentials`.

---

## Paso 1: Crear tu App oficial en Kick Developers (solo vos, una sola vez)

1. Abrí https://kick.com/settings/developer e iniciá sesión con tu cuenta.
2. Creá una nueva aplicación (por ejemplo: **Comfy Companion Plus**).
3. En **Redirect URL**, poné exactamente la URL que te va a dar Cloudflare + `/kick/callback`:
   ```text
   https://comfy-companion-auth.<tu-subdominio>.workers.dev/kick/callback
   ```
   *(Podés crear primero el Worker en el Paso 2 para copiar el `<tu-subdominio>` exacto y después pegarlo acá.)*
4. Marcá estos **permisos (Scopes)**:
   - `user:read`
   - `channel:read`
   - `channel:write`
   - `chat:write`
   - `moderation:ban`
   - `moderation:chat_message:manage`
   - `channel:rewards:read`
   - `kicks:read`
5. Guardá la App y copiá tu **Client ID** y **Client Secret**.

---

## Paso 2: Desplegar gratis en Cloudflare Workers

### Opción A — Desde el Dashboard Web (sin consola, ~2 minutos)

1. Creá una cuenta gratuita en https://dash.cloudflare.com/ (no pide tarjeta).
2. En el menú izquierdo entrá a **Workers & Pages** → **Create** → **Create Worker**.
3. Poné de nombre `comfy-companion-auth` y hacé clic en **Deploy**.
4. Entrá a **Edit code**, borrá el código de ejemplo, pegá todo el contenido de [`src/index.js`](src/index.js) y hacé clic en **Deploy**.
5. Volvé a la vista del Worker → **Settings** → **Variables and Secrets** → agregá **2 secretos (Type: Secret)**:
   - `KICK_CLIENT_ID` = tu Client ID de Kick
   - `KICK_CLIENT_SECRET` = tu Client Secret de Kick
6. Copiá tu URL pública `https://comfy-companion-auth.<tu-subdominio>.workers.dev` y pegá `<esa-url>/kick/callback` como **Redirect URL** en Kick Developers (Paso 1).

### Opción B — Con terminal (Wrangler CLI)

```bash
cd auth-broker
npx wrangler login
npx wrangler secret put KICK_CLIENT_ID
npx wrangler secret put KICK_CLIENT_SECRET
npx wrangler deploy
```

Wrangler te mostrará la URL final `https://comfy-companion-auth.<tu-subdominio>.workers.dev`.

---

## Paso 3: Verificar que quedó funcionando

Abrí en tu navegador:

```text
https://comfy-companion-auth.<tu-subdominio>.workers.dev/health
```

Deberías ver algo así:

```json
{
  "ok": true,
  "service": "comfy-companion-auth-broker",
  "version": "1.0.0",
  "kickConfigured": true,
  "callbackUrl": "https://comfy-companion-auth.<tu-subdominio>.workers.dev/kick/callback"
}
```

Confirmá que `"kickConfigured": true` y que `"callbackUrl"` coincide **carácter por carácter** con la Redirect URL cargada en Kick Developers.

---

## Paso 4: Conectarlo a Comfy Companion Plus

### Uso inmediato (sin recompilar)
1. Abrí **Comfy Companion Plus** → pestaña **Configuración (Privado)** → tarjeta **Kick**.
2. En **Opción 1 — Login 1-Clic con Kick**, pegá `https://comfy-companion-auth.<tu-subdominio>.workers.dev`.
3. Hacé clic en **Iniciar sesión con Kick (1-Clic)** y autorizá en Kick.

### Dejarlo integrado de fábrica en los releases (`.exe` / `.zip`)
1. En tu repo de GitHub (`Comfy-Companion-Plus`), andá a **Settings** → **Secrets and variables** → **Actions** → pestaña **Variables**.
2. Creá una variable llamada **`COMFY_KICK_BROKER_URL`** con el valor `https://comfy-companion-auth.<tu-subdominio>.workers.dev` *(no es un secreto: el Client Secret sigue viviendo únicamente dentro de Cloudflare)*.
3. El próximo tag `v*` que subas compilará el `.exe` con el Login 1-Clic ya listo de fábrica para cualquier usuario.

---

## Pruebas locales del Worker

```bash
cd auth-broker
node --test test.mjs
```

const KICK_OAUTH_BASE = "https://id.kick.com";
const KICK_USER_AGENT =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const DEFAULT_KICK_SCOPES = [
  "user:read",
  "channel:read",
  "channel:write",
  "chat:write",
  "moderation:ban",
  "moderation:chat_message:manage",
  "channel:rewards:read",
  "kicks:read",
];

// Explicitly excludes streamkey:read and any sensitive scope not needed by the app.
const ALLOWED_SCOPES = new Set([
  ...DEFAULT_KICK_SCOPES,
  "events:subscribe",
  "channel:rewards:write",
]);

const LOOPBACK_ORIGIN_RE = /^http:\/\/(127\.0\.0\.1|localhost)(:\d+)?$/i;
const CLIENT_STATE_RE = /^[A-Za-z0-9_-]{16,128}$/;
const CODE_CHALLENGE_RE = /^[A-Za-z0-9_-]{43,128}$/;
const PACKED_STATE_RE = /^v1\.(ip|lh)\.(\d{4,5})\.([A-Za-z0-9_-]{16,128})$/;

export function sanitizeScopes(rawScope) {
  if (typeof rawScope !== "string" || !rawScope.trim()) {
    return DEFAULT_KICK_SCOPES.join(" ");
  }
  const seen = new Set();
  const filtered = [];
  for (const part of rawScope.trim().split(/\s+/)) {
    if (ALLOWED_SCOPES.has(part) && !seen.has(part)) {
      seen.add(part);
      filtered.push(part);
    }
  }
  return filtered.length > 0 ? filtered.join(" ") : DEFAULT_KICK_SCOPES.join(" ");
}

export function packState(host, port, clientState) {
  const hostCode = host === "127.0.0.1" ? "ip" : host === "localhost" ? "lh" : null;
  if (!hostCode) {
    throw new Error("Host local inválido. Solo se permite 127.0.0.1 o localhost.");
  }
  const portNum = Number(port);
  if (!Number.isInteger(portNum) || portNum < 1024 || portNum > 65535) {
    throw new Error("Puerto local inválido (debe estar entre 1024 y 65535).");
  }
  if (typeof clientState !== "string" || !CLIENT_STATE_RE.test(clientState)) {
    throw new Error("Parámetro state inválido.");
  }
  // Encoding 127.0.0.1 as "ip" prevents the literal IP from appearing in Kick's authorize URL.
  return `v1.${hostCode}.${portNum}.${clientState}`;
}

export function unpackState(raw) {
  if (typeof raw !== "string") return null;
  const m = PACKED_STATE_RE.exec(raw.trim());
  if (!m) return null;
  const host = m[1] === "ip" ? "127.0.0.1" : "localhost";
  const port = Number(m[2]);
  if (!Number.isInteger(port) || port < 1024 || port > 65535) return null;
  return { host, port, clientState: m[3] };
}

function corsHeaders(request) {
  const origin = request.headers.get("Origin") || "";
  const headers = {
    "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
    "Access-Control-Allow-Headers": "Content-Type, Accept",
    "Access-Control-Max-Age": "600",
    Vary: "Origin",
  };
  if (LOOPBACK_ORIGIN_RE.test(origin)) {
    headers["Access-Control-Allow-Origin"] = origin;
  }
  return headers;
}

function jsonResponse(request, status, payload) {
  return new Response(JSON.stringify(payload), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      ...corsHeaders(request),
    },
  });
}

function htmlError(status, title, detail) {
  const esc = (s) =>
    String(s)
      .replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;")
      .replaceAll('"', "&quot;");
  const html = `<!DOCTYPE html>
<html lang="es">
<head>
  <meta charset="UTF-8" />
  <title>${esc(title)}</title>
  <style>
    body { margin:0; font-family:'Segoe UI',sans-serif; background:#0d1310; color:#f4f4f8; display:flex; align-items:center; justify-content:center; height:100vh; }
    .box { background:#181425; border:2px solid #ef4444; border-radius:16px; padding:28px 34px; max-width:460px; text-align:center; box-shadow:0 14px 40px rgba(0,0,0,0.5); }
    h2 { margin:0 0 10px; font-size:20px; }
    p { margin:0; font-size:14px; color:#d1d5db; line-height:1.5; }
  </style>
</head>
<body>
  <div class="box">
    <h2>${esc(title)}</h2>
    <p>${esc(detail)}</p>
  </div>
</body>
</html>`;
  return new Response(html, {
    status,
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
    },
  });
}

async function parseRequestParams(request) {
  const ct = (request.headers.get("Content-Type") || "").toLowerCase();
  const raw = await request.text();
  if (!raw.trim()) return {};
  if (ct.includes("application/json")) {
    try {
      const parsed = JSON.parse(raw);
      return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
    } catch {
      return null;
    }
  }
  if (ct.includes("application/x-www-form-urlencoded")) {
    const out = {};
    for (const [k, v] of new URLSearchParams(raw)) {
      out[k] = v;
    }
    return out;
  }
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    const out = {};
    for (const [k, v] of new URLSearchParams(raw)) {
      out[k] = v;
    }
    return out;
  }
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const path = url.pathname.replace(/\/+$/, "") || "/";
    const method = request.method.toUpperCase();

    if (method === "OPTIONS") {
      return new Response(null, {
        status: 204,
        headers: {
          "Cache-Control": "no-store",
          ...corsHeaders(request),
        },
      });
    }

    const clientId = String(env?.KICK_CLIENT_ID || "").trim();
    const clientSecret = String(env?.KICK_CLIENT_SECRET || "").trim();
    const kickConfigured = Boolean(clientId && clientSecret);
    const callbackUrl = `${url.origin}/kick/callback`;

    if (method === "GET" && (path === "/" || path === "/health")) {
      return jsonResponse(request, 200, {
        ok: true,
        service: "comfy-companion-auth-broker",
        version: "1.0.0",
        kickConfigured,
        callbackUrl,
      });
    }

    if (method === "GET" && path === "/kick/login") {
      if (!kickConfigured) {
        return jsonResponse(request, 503, {
          ok: false,
          error: "El broker no tiene configurados KICK_CLIENT_ID y KICK_CLIENT_SECRET.",
        });
      }

      const host = (url.searchParams.get("host") || "127.0.0.1").trim().toLowerCase();
      const portRaw = (url.searchParams.get("port") || "3800").trim();
      const codeChallenge = (url.searchParams.get("code_challenge") || "").trim();
      const clientState = (url.searchParams.get("state") || "").trim();
      const scope = sanitizeScopes(url.searchParams.get("scope") || "");

      if (!CODE_CHALLENGE_RE.test(codeChallenge)) {
        return jsonResponse(request, 400, {
          ok: false,
          error: "code_challenge PKCE inválido.",
        });
      }

      let brokerState;
      try {
        brokerState = packState(host, portRaw, clientState);
      } catch (err) {
        return jsonResponse(request, 400, {
          ok: false,
          error: err.message,
        });
      }

      const authUrl = new URL(`${KICK_OAUTH_BASE}/oauth/authorize`);
      authUrl.searchParams.set("response_type", "code");
      authUrl.searchParams.set("client_id", clientId);
      authUrl.searchParams.set("redirect_uri", callbackUrl);
      authUrl.searchParams.set("scope", scope);
      authUrl.searchParams.set("code_challenge", codeChallenge);
      authUrl.searchParams.set("code_challenge_method", "S256");
      authUrl.searchParams.set("state", brokerState);

      return new Response(null, {
        status: 302,
        headers: {
          Location: authUrl.toString(),
          "Cache-Control": "no-store",
        },
      });
    }

    if (method === "GET" && path === "/kick/callback") {
      const rawState = url.searchParams.get("state") || "";
      const parsed = unpackState(rawState);
      if (!parsed) {
        return htmlError(
          400,
          "Sesión OAuth inválida",
          "El parámetro state es inválido o no pertenece a Comfy Companion Plus."
        );
      }

      const target = new URL(`http://${parsed.host}:${parsed.port}/auth/kick/callback`);
      target.searchParams.set("state", parsed.clientState);

      const err = url.searchParams.get("error");
      const errDesc = url.searchParams.get("error_description");
      const code = url.searchParams.get("code");

      if (err) {
        target.searchParams.set("error", err);
        if (errDesc) target.searchParams.set("error_description", errDesc);
      } else if (code) {
        target.searchParams.set("code", code);
      } else {
        target.searchParams.set("error", "missing_code");
        target.searchParams.set("error_description", "Kick no devolvió un código de autorización.");
      }

      return new Response(null, {
        status: 302,
        headers: {
          Location: target.toString(),
          "Cache-Control": "no-store",
        },
      });
    }

    if (method === "POST" && path === "/kick/token") {
      if (!kickConfigured) {
        return jsonResponse(request, 503, {
          ok: false,
          error: "El broker no tiene configurados KICK_CLIENT_ID y KICK_CLIENT_SECRET.",
        });
      }

      const params = await parseRequestParams(request);
      if (params === null) {
        return jsonResponse(request, 400, { ok: false, error: "JSON inválido." });
      }

      const grantType = String(params.grant_type || "").trim();
      const form = new URLSearchParams();
      form.set("grant_type", grantType);
      form.set("client_id", clientId);
      form.set("client_secret", clientSecret);

      if (grantType === "authorization_code") {
        const code = String(params.code || "").trim();
        const codeVerifier = String(params.code_verifier || "").trim();
        if (!code || !codeVerifier) {
          return jsonResponse(request, 400, {
            ok: false,
            error: "Faltan code o code_verifier.",
          });
        }
        form.set("redirect_uri", callbackUrl);
        form.set("code", code);
        form.set("code_verifier", codeVerifier);
      } else if (grantType === "refresh_token") {
        const refreshToken = String(params.refresh_token || "").trim();
        if (!refreshToken) {
          return jsonResponse(request, 400, {
            ok: false,
            error: "Falta refresh_token.",
          });
        }
        form.set("refresh_token", refreshToken);
      } else {
        return jsonResponse(request, 400, {
          ok: false,
          error: "grant_type no permitido. Solo authorization_code o refresh_token.",
        });
      }

      let upstream;
      try {
        upstream = await fetch(`${KICK_OAUTH_BASE}/oauth/token`, {
          method: "POST",
          headers: {
            "Content-Type": "application/x-www-form-urlencoded",
            Accept: "application/json",
            "User-Agent": KICK_USER_AGENT,
          },
          body: form.toString(),
        });
      } catch (err) {
        return jsonResponse(request, 502, {
          ok: false,
          error: `Error contactando a Kick OAuth: ${err.message || err}`,
        });
      }

      const bodyText = await upstream.text();
      return new Response(bodyText, {
        status: upstream.status,
        headers: {
          "Content-Type": upstream.headers.get("Content-Type") || "application/json; charset=utf-8",
          "Cache-Control": "no-store",
          ...corsHeaders(request),
        },
      });
    }

    if (method === "POST" && path === "/kick/revoke") {
      const params = await parseRequestParams(request);
      if (params === null) {
        return jsonResponse(request, 400, { ok: false, error: "JSON inválido." });
      }
      const token = String(params.token || "").trim();
      const hint = String(params.token_hint_type || "access_token").trim();
      if (!token) {
        return jsonResponse(request, 400, { ok: false, error: "Falta token." });
      }
      const revokeUrl = new URL(`${KICK_OAUTH_BASE}/oauth/revoke`);
      revokeUrl.searchParams.set("token", token);
      if (hint === "access_token" || hint === "refresh_token") {
        revokeUrl.searchParams.set("token_hint_type", hint);
      }
      try {
        const upstream = await fetch(revokeUrl.toString(), {
          method: "POST",
          headers: {
            "Content-Type": "application/x-www-form-urlencoded",
            "User-Agent": KICK_USER_AGENT,
          },
        });
        return jsonResponse(request, upstream.ok ? 200 : upstream.status, { ok: upstream.ok });
      } catch (err) {
        return jsonResponse(request, 502, {
          ok: false,
          error: `Error revocando token en Kick: ${err.message || err}`,
        });
      }
    }

    return jsonResponse(request, 404, { ok: false, error: "Ruta no encontrada." });
  },
};

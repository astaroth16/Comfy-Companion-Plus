import test from "node:test";
import assert from "node:assert/strict";
import worker, { packState, unpackState, sanitizeScopes } from "./src/index.js";

const ENV = {
  KICK_CLIENT_ID: "test-client-id-123",
  KICK_CLIENT_SECRET: "test-client-secret-xyz",
};
const ORIGIN = "https://comfy-companion-auth.example.workers.dev";
const VALID_CHALLENGE = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const VALID_STATE = "abcdefghijklmnop123456";

test("GET /health reports kickConfigured and hides secrets", async () => {
  const res = await worker.fetch(new Request(`${ORIGIN}/health`), ENV);
  assert.equal(res.status, 200);
  const body = await res.json();
  assert.equal(body.ok, true);
  assert.equal(body.kickConfigured, true);
  assert.equal(body.callbackUrl, `${ORIGIN}/kick/callback`);
  assert.equal(JSON.stringify(body).includes(ENV.KICK_CLIENT_ID), false);
  assert.equal(JSON.stringify(body).includes(ENV.KICK_CLIENT_SECRET), false);
});

test("packState/unpackState encodes 127.0.0.1 and localhost safely", () => {
  const packedIp = packState("127.0.0.1", 3800, VALID_STATE);
  assert.equal(packedIp.includes("127.0.0.1"), false);
  assert.deepEqual(unpackState(packedIp), {
    host: "127.0.0.1",
    port: 3800,
    clientState: VALID_STATE,
  });

  const packedLh = packState("localhost", 4567, VALID_STATE);
  assert.deepEqual(unpackState(packedLh), {
    host: "localhost",
    port: 4567,
    clientState: VALID_STATE,
  });

  assert.throws(() => packState("evil.com", 3800, VALID_STATE));
  assert.throws(() => packState("127.0.0.1", 80, VALID_STATE));
  assert.throws(() => packState("127.0.0.1", 70000, VALID_STATE));
  assert.equal(unpackState("v1.xx.3800." + VALID_STATE), null);
});

test("sanitizeScopes removes disallowed scopes like streamkey:read", () => {
  const out = sanitizeScopes("user:read streamkey:read chat:write bogus:scope chat:write");
  assert.equal(out, "user:read chat:write");
});

test("GET /kick/login validates inputs and avoids literal 127.0.0.1 in Location", async () => {
  const badHost = await worker.fetch(
    new Request(`${ORIGIN}/kick/login?host=evil.com&port=3800&code_challenge=${VALID_CHALLENGE}&state=${VALID_STATE}`),
    ENV
  );
  assert.equal(badHost.status, 400);

  const badPort = await worker.fetch(
    new Request(`${ORIGIN}/kick/login?host=127.0.0.1&port=80&code_challenge=${VALID_CHALLENGE}&state=${VALID_STATE}`),
    ENV
  );
  assert.equal(badPort.status, 400);

  const badChallenge = await worker.fetch(
    new Request(`${ORIGIN}/kick/login?host=127.0.0.1&port=3800&code_challenge=short&state=${VALID_STATE}`),
    ENV
  );
  assert.equal(badChallenge.status, 400);

  const ok = await worker.fetch(
    new Request(
      `${ORIGIN}/kick/login?host=127.0.0.1&port=3800&code_challenge=${VALID_CHALLENGE}&state=${VALID_STATE}&scope=user:read%20streamkey:read%20chat:write`
    ),
    ENV
  );
  assert.equal(ok.status, 302);
  const loc = ok.headers.get("Location");
  assert.equal(loc.includes("127.0.0.1"), false);
  const authUrl = new URL(loc);
  assert.equal(authUrl.origin, "https://id.kick.com");
  assert.equal(authUrl.searchParams.get("client_id"), ENV.KICK_CLIENT_ID);
  assert.equal(authUrl.searchParams.get("redirect_uri"), `${ORIGIN}/kick/callback`);
  assert.equal(authUrl.searchParams.get("scope"), "user:read chat:write");
  assert.equal(authUrl.searchParams.get("code_challenge_method"), "S256");
});

test("GET /kick/callback redirects only loopback targets and rejects bad state", async () => {
  const ipState = packState("127.0.0.1", 3800, VALID_STATE);
  const resIp = await worker.fetch(
    new Request(`${ORIGIN}/kick/callback?code=abc123&state=${ipState}`),
    ENV
  );
  assert.equal(resIp.status, 302);
  assert.equal(
    resIp.headers.get("Location"),
    `http://127.0.0.1:3800/auth/kick/callback?state=${VALID_STATE}&code=abc123`
  );

  const lhState = packState("localhost", 4567, VALID_STATE);
  const resLh = await worker.fetch(
    new Request(`${ORIGIN}/kick/callback?code=xyz789&state=${lhState}`),
    ENV
  );
  assert.equal(resLh.status, 302);
  assert.equal(
    resLh.headers.get("Location"),
    `http://localhost:4567/auth/kick/callback?state=${VALID_STATE}&code=xyz789`
  );

  const resErr = await worker.fetch(
    new Request(`${ORIGIN}/kick/callback?error=access_denied&error_description=User%20denied&state=${ipState}`),
    ENV
  );
  assert.equal(resErr.status, 302);
  const errLoc = new URL(resErr.headers.get("Location"));
  assert.equal(errLoc.origin, "http://127.0.0.1:3800");
  assert.equal(errLoc.searchParams.get("error"), "access_denied");
  assert.equal(errLoc.searchParams.get("state"), VALID_STATE);

  const badState = await worker.fetch(
    new Request(`${ORIGIN}/kick/callback?code=abc&state=forged`),
    ENV
  );
  assert.equal(badState.status, 400);
  assert.match(badState.headers.get("Content-Type"), /text\/html/);
});

test("POST /kick/token rejects client_credentials and proxies valid grants with secret & User-Agent", async () => {
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, init) => {
    calls.push({ url: String(url), init });
    return new Response(
      JSON.stringify({ access_token: "tok_new", refresh_token: "ref_new", expires_in: 7200 }),
      { status: 200, headers: { "Content-Type": "application/json" } }
    );
  };

  try {
    const blocked = await worker.fetch(
      new Request(`${ORIGIN}/kick/token`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: "http://127.0.0.1:3800" },
        body: JSON.stringify({ grant_type: "client_credentials" }),
      }),
      ENV
    );
    assert.equal(blocked.status, 400);
    assert.equal(calls.length, 0);

    const authCodeRes = await worker.fetch(
      new Request(`${ORIGIN}/kick/token`, {
        method: "POST",
        headers: {
          "Content-Type": "application/x-www-form-urlencoded",
          Origin: "http://127.0.0.1:3800",
        },
        body: "grant_type=authorization_code&code=mycode&code_verifier=myverifier&redirect_uri=https://evil.test",
      }),
      ENV
    );
    assert.equal(authCodeRes.status, 200);
    assert.equal(authCodeRes.headers.get("Cache-Control"), "no-store");
    assert.equal(authCodeRes.headers.get("Access-Control-Allow-Origin"), "http://127.0.0.1:3800");
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "https://id.kick.com/oauth/token");
    assert.ok(calls[0].init.headers["User-Agent"].includes("Mozilla/5.0"));
    const sent1 = new URLSearchParams(calls[0].init.body);
    assert.equal(sent1.get("client_id"), ENV.KICK_CLIENT_ID);
    assert.equal(sent1.get("client_secret"), ENV.KICK_CLIENT_SECRET);
    assert.equal(sent1.get("redirect_uri"), `${ORIGIN}/kick/callback`);
    assert.equal(sent1.get("code"), "mycode");

    const refreshRes = await worker.fetch(
      new Request(`${ORIGIN}/kick/token`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: "https://not-loopback.example" },
        body: JSON.stringify({ grant_type: "refresh_token", refresh_token: "ref_old" }),
      }),
      ENV
    );
    assert.equal(refreshRes.status, 200);
    assert.equal(refreshRes.headers.get("Access-Control-Allow-Origin"), null);
    const sent2 = new URLSearchParams(calls[1].init.body);
    assert.equal(sent2.get("grant_type"), "refresh_token");
    assert.equal(sent2.get("refresh_token"), "ref_old");
    assert.equal(sent2.get("client_secret"), ENV.KICK_CLIENT_SECRET);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

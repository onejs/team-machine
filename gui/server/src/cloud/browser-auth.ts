import { DurableObject } from "cloudflare:workers";
import { singleUseClaimAccepted } from "./browser-auth-contract";
import { decodeBrowserBootstrapMaterial } from "../../../features/tm/cloud/browserBootstrapContract";

export const BROWSER_SESSION_COOKIE = "__Host-tm_session";
export const BROWSER_BOOTSTRAP_TTL_MS = 10 * 60 * 1000;
export const BROWSER_SESSION_TTL_MS = 8 * 60 * 60 * 1000;

export type BrowserSessionClaims = {
  userID: string;
  networkID: string;
  deviceID: string;
  role: "device";
  enrollmentRequestID?: string;
  keyFingerprint: string;
};

type AuthEnv = Record<string, never>;

export class AgentbusBrowserAuthDurableObject extends DurableObject<AuthEnv> {
  constructor(ctx: DurableObjectState, env: AuthEnv) {
    super(ctx, env);
    ctx.storage.sql.exec(`
      CREATE TABLE IF NOT EXISTS browser_bootstrap (
        secret_hash TEXT PRIMARY KEY,
        network_id TEXT NOT NULL,
        issued_by_device_id TEXT NOT NULL,
        expires_at_ms INTEGER NOT NULL,
        used_at_ms INTEGER,
        anchor_json TEXT NOT NULL,
        signed_approval_json TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS browser_session (
        session_hash TEXT PRIMARY KEY,
        network_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL,
        expires_at_ms INTEGER NOT NULL,
        revoked_at_ms INTEGER,
        enrollment_request_id TEXT,
        key_fingerprint TEXT NOT NULL,
        anchor_json TEXT NOT NULL,
        signed_approval_json TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS browser_rate_limit (
        rate_key TEXT PRIMARY KEY,
        window_started_at_ms INTEGER NOT NULL,
        attempts INTEGER NOT NULL
      );
    `);
    for (const statement of [
      "ALTER TABLE browser_bootstrap ADD COLUMN anchor_json TEXT NOT NULL DEFAULT '{}'",
      "ALTER TABLE browser_bootstrap ADD COLUMN signed_approval_json TEXT NOT NULL DEFAULT '{}'",
      "ALTER TABLE browser_session ADD COLUMN enrollment_request_id TEXT",
      "ALTER TABLE browser_session ADD COLUMN key_fingerprint TEXT NOT NULL DEFAULT ''",
      "ALTER TABLE browser_session ADD COLUMN anchor_json TEXT NOT NULL DEFAULT '{}'",
      "ALTER TABLE browser_session ADD COLUMN signed_approval_json TEXT NOT NULL DEFAULT '{}'",
    ]) {
      try { ctx.storage.sql.exec(statement); } catch { /* already migrated */ }
    }
  }

  async fetch(request: Request): Promise<Response> {
    const path = new URL(request.url).pathname;
    try {
      if (request.method === "POST" && path === "/issue") return this.#issue(request);
      if (request.method === "POST" && path === "/exchange") return this.#exchange(request);
      if (request.method === "POST" && path === "/validate") return this.#validate(request);
      if (request.method === "POST" && path === "/bind") return this.#bind(request);
      if (request.method === "POST" && path === "/logout") return this.#logout(request);
      return json({ error: "not found" }, 404);
    } catch (error) {
      const status = error instanceof BrowserAuthError ? error.status : 400;
      return json({ error: error instanceof Error ? error.message : "invalid browser auth request" }, status);
    }
  }

  async #issue(request: Request) {
    const body = await exactBody(request, ["anchor_device_id", "bootstrap_secret", "issued_by_device_id", "network_id"]);
    validNetworkID(body.network_id);
    requiredID(body.issued_by_device_id, "issued_by_device_id");
    requiredID(body.anchor_device_id, "anchor_device_id");
    if (body.anchor_device_id !== body.issued_by_device_id) {
      throw new BrowserAuthError("browser bootstrap issuer does not match its anchor", 403);
    }
    if (typeof body.bootstrap_secret !== "string" || body.bootstrap_secret.length < 48 || !body.bootstrap_secret.startsWith(`${body.network_id}.`)) {
      throw new Error("browser bootstrap secret must be scoped to its network");
    }
    const material = decodeBrowserBootstrapMaterial(body.bootstrap_secret);
    if (material.network_id !== body.network_id) throw new Error("browser bootstrap network mismatch");
    if (material.anchor.cloud.deviceID !== body.anchor_device_id) {
      throw new BrowserAuthError("browser bootstrap anchor is not issued by this device", 403);
    }
    await this.#rateLimit(`issue:${request.headers.get("cf-connecting-ip") ?? "unknown"}`, 10);
    const secret = body.bootstrap_secret;
    const now = Date.now();
    this.ctx.storage.sql.exec(
      `INSERT INTO browser_bootstrap
       (secret_hash, network_id, issued_by_device_id, expires_at_ms, anchor_json, signed_approval_json)
       VALUES (?, ?, ?, ?, ?, ?)`,
      await hashSecret(secret),
      body.network_id,
      body.issued_by_device_id,
      now + BROWSER_BOOTSTRAP_TTL_MS,
      "{}",
      "{}",
    );
    return json({ version: 1, bootstrap_secret: secret, expires_at_ms: now + BROWSER_BOOTSTRAP_TTL_MS });
  }

  async #exchange(request: Request) {
    const body = await exactBody(request, ["bootstrap_secret", "device_id", "key_fingerprint"]);
    if (typeof body.bootstrap_secret !== "string" || body.bootstrap_secret.length < 32) {
      throw new Error("invalid bootstrap secret");
    }
    requiredID(body.device_id, "device_id");
    if (typeof body.key_fingerprint !== "string" || body.key_fingerprint.length < 16) throw new Error("invalid browser key fingerprint");
    await this.#rateLimit(`exchange:${request.headers.get("cf-connecting-ip") ?? "unknown"}`, 12);
    const now = Date.now();
    const secretHash = await hashSecret(body.bootstrap_secret);
    const bootstrap = this.#rows<{
      network_id: string;
      expires_at_ms: number;
      used_at_ms: number | null;
      anchor_json: string;
      signed_approval_json: string;
    }>("SELECT network_id, expires_at_ms, used_at_ms, anchor_json, signed_approval_json FROM browser_bootstrap WHERE secret_hash = ?", secretHash)[0];
    if (!bootstrap || bootstrap.used_at_ms !== null || bootstrap.expires_at_ms <= now) {
      throw new Error("bootstrap secret is invalid, expired, or already used");
    }
    const sessionToken = `${bootstrap.network_id}.${randomSecret()}`;
    let claimed = false;
    await this.ctx.storage.transaction(async () => {
      const result = this.ctx.storage.sql.exec(
        "UPDATE browser_bootstrap SET used_at_ms = ? WHERE secret_hash = ? AND used_at_ms IS NULL AND expires_at_ms > ?",
        now,
        secretHash,
        now,
      );
      if (!singleUseClaimAccepted(result.rowsWritten, bootstrap.expires_at_ms, now)) throw new BrowserAuthError("bootstrap secret is invalid, expired, or already used", 409);
      claimed = true;
      this.ctx.storage.sql.exec(
        `INSERT INTO browser_session
         (session_hash, network_id, device_id, created_at_ms, expires_at_ms, key_fingerprint, anchor_json, signed_approval_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
        await hashSecret(sessionToken),
        bootstrap.network_id,
        body.device_id,
        now,
        now + BROWSER_SESSION_TTL_MS,
        body.key_fingerprint,
        bootstrap.anchor_json,
        bootstrap.signed_approval_json,
      );
    });
    if (!claimed) throw new BrowserAuthError("bootstrap secret was not claimed", 409);
    return json({ version: 1, session_token: sessionToken, network_id: bootstrap.network_id, device_id: body.device_id });
  }

  async #validate(request: Request) {
    const token = request.headers.get("x-tm-session");
    if (!token) return json({ error: "missing browser session" }, 401);
    await this.#rateLimit(`validate:${await hashSecret(token)}`, 120);
    const row = this.#rows<{
      network_id: string;
      device_id: string;
      expires_at_ms: number;
      revoked_at_ms: number | null;
      enrollment_request_id: string | null;
      key_fingerprint: string;
      anchor_json: string;
      signed_approval_json: string;
    }>("SELECT network_id, device_id, expires_at_ms, revoked_at_ms, enrollment_request_id, key_fingerprint, anchor_json, signed_approval_json FROM browser_session WHERE session_hash = ?", await hashSecret(token))[0];
    if (!row || row.revoked_at_ms !== null || row.expires_at_ms <= Date.now()) return json({ error: "browser session is invalid or expired" }, 401);
    return json({ userID: row.device_id, networkID: row.network_id, deviceID: row.device_id, role: "device", enrollmentRequestID: row.enrollment_request_id ?? undefined, keyFingerprint: row.key_fingerprint });
  }

  async #bind(request: Request) {
    const token = request.headers.get("x-tm-session");
    const body = await exactBody(request, ["enrollment_request_id", "key_fingerprint"]);
    if (!token || typeof body.enrollment_request_id !== "string" || typeof body.key_fingerprint !== "string") throw new Error("invalid browser enrollment binding");
    const result = this.ctx.storage.sql.exec(
      "UPDATE browser_session SET enrollment_request_id = ? WHERE session_hash = ? AND revoked_at_ms IS NULL AND (enrollment_request_id IS NULL OR enrollment_request_id = ?) AND key_fingerprint = ?",
      body.enrollment_request_id, await hashSecret(token), body.enrollment_request_id, body.key_fingerprint,
    );
    if (result.rowsWritten !== 1) throw new BrowserAuthError("browser session enrollment binding rejected", 409);
    return new Response(null, { status: 204 });
  }

  async #logout(request: Request) {
    const token = request.headers.get("x-tm-session");
    if (token) this.ctx.storage.sql.exec("UPDATE browser_session SET revoked_at_ms = ? WHERE session_hash = ?", Date.now(), await hashSecret(token));
    return new Response(null, { status: 204 });
  }

  #rows<Row extends Record<string, unknown>>(query: string, ...params: unknown[]): Row[] {
    return this.ctx.storage.sql.exec<Row & Record<string, SqlStorageValue>>(query, ...params).toArray();
  }

  async #rateLimit(key: string, limit: number) {
    const now = Date.now();
    this.ctx.storage.sql.exec("DELETE FROM browser_bootstrap WHERE expires_at_ms < ?", now - BROWSER_BOOTSTRAP_TTL_MS);
    this.ctx.storage.sql.exec("DELETE FROM browser_session WHERE expires_at_ms < ?", now - BROWSER_SESSION_TTL_MS);
    this.ctx.storage.sql.exec("DELETE FROM browser_rate_limit WHERE window_started_at_ms < ?", now - 2 * 60_000);
    const current = this.#rows<{ window_started_at_ms: number; attempts: number }>("SELECT window_started_at_ms, attempts FROM browser_rate_limit WHERE rate_key = ?", key)[0];
    if (!current || now - current.window_started_at_ms >= 60_000) {
      this.ctx.storage.sql.exec("INSERT INTO browser_rate_limit (rate_key, window_started_at_ms, attempts) VALUES (?, ?, 1) ON CONFLICT(rate_key) DO UPDATE SET window_started_at_ms = excluded.window_started_at_ms, attempts = 1", key, now);
      return;
    }
    if (current.attempts >= limit) throw new BrowserAuthError("browser auth rate limit exceeded", 429);
    this.ctx.storage.sql.exec("UPDATE browser_rate_limit SET attempts = attempts + 1 WHERE rate_key = ?", key);
  }
}

class BrowserAuthError extends Error {
  constructor(message: string, readonly status: number) {
    super(message);
  }
}

export async function hashSecret(value: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value));
  return [...new Uint8Array(digest)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

function randomSecret(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  return btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

async function exactBody(request: Request, keys: readonly string[]) {
  const bytes = new Uint8Array(await request.arrayBuffer());
  if (bytes.byteLength > 256 * 1024) throw new Error("browser auth request is too large");
  let value: unknown;
  try { value = JSON.parse(new TextDecoder().decode(bytes)); } catch { throw new Error("browser auth request is not valid JSON"); }
  if (!isRecord(value) || Object.keys(value).length !== keys.length || keys.some((key) => !(key in value))) throw new Error("browser auth request has unexpected fields");
  return value;
}

function validNetworkID(value: unknown): asserts value is string {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]{1,128}$/.test(value)) throw new Error("invalid network id");
}

function requiredID(value: unknown, name: string): asserts value is string {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]{1,128}$/.test(value)) throw new Error(`invalid ${name}`);
}

function isRecord(value: unknown): value is Record<string, any> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function json(value: unknown, status = 200) {
  return Response.json(value, { status, headers: { "cache-control": "no-store" } });
}

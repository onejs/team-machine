import { DurableObject } from "cloudflare:workers";

import {
  CONTENT_KEY_WRAP_SUITE,
  POSSESSION_PROOF_ALGORITHM,
  X25519_ALGORITHM,
  type EncryptionEnrollmentStatusV1,
  type PossessionAcknowledgementV1,
  type WrappedContentKeyV1,
  type X25519RecipientV1,
} from "../../../features/tm/encryption/protocol";

export const CLOUD_CLAIMS_HEADER = "x-team-machine-cloud-claims";

export type BetaClaims = {
  userID: string;
  networkID: string;
  deviceID: string;
  role: "machine-writer" | "device" | "approver" | "admin";
  sourceID?: string;
  codecID?: string;
};

type EnrollmentEnv = Record<string, never>;

const MAX_ENROLLMENTS = 16;
const UNWRAPPED_PENDING_TTL_MS = 15 * 60 * 1000;
const MAX_REQUEST_BYTES = 16 * 1024;

type EnrollmentRow = {
  request_id: string;
  device_id: string;
  public_key: string;
  key_fingerprint: string;
  state: "pending" | "active" | "revoked";
  created_at_ms: number;
  activated_at_ms: number | null;
  revoked_at_ms: number | null;
  successor_key_fingerprint: string | null;
};

type WrapRow = {
  request_id: string;
  epoch: number;
  encapsulated_key: string;
  ciphertext: string;
  possession_proof: string;
};

export class AgentbusEnrollmentDurableObject extends DurableObject<EnrollmentEnv> {
  constructor(ctx: DurableObjectState, env: EnrollmentEnv) {
    super(ctx, env);
    ctx.storage.sql.exec(`
      CREATE TABLE IF NOT EXISTS agentbus_network_epoch (
        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
        current_epoch INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS agentbus_enrollment (
        request_id TEXT PRIMARY KEY,
        device_id TEXT NOT NULL,
        public_key TEXT NOT NULL,
        key_fingerprint TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('pending', 'active', 'revoked')),
        created_at_ms INTEGER NOT NULL,
        activated_at_ms INTEGER,
        revoked_at_ms INTEGER,
        successor_key_fingerprint TEXT,
        UNIQUE(device_id, key_fingerprint)
      );
      CREATE TABLE IF NOT EXISTS agentbus_wrapped_key (
        request_id TEXT NOT NULL,
        epoch INTEGER NOT NULL,
        encapsulated_key TEXT NOT NULL,
        ciphertext TEXT NOT NULL,
        possession_proof TEXT NOT NULL,
        uploaded_by_device_id TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL,
        PRIMARY KEY(request_id, epoch),
        FOREIGN KEY(request_id) REFERENCES agentbus_enrollment(request_id)
      );
      CREATE TABLE IF NOT EXISTS agentbus_enrollment_ack (
        request_id TEXT NOT NULL,
        epoch INTEGER NOT NULL,
        acknowledged_at_ms INTEGER NOT NULL,
        PRIMARY KEY(request_id, epoch),
        FOREIGN KEY(request_id) REFERENCES agentbus_enrollment(request_id)
      );
    `);
  }

  async fetch(request: Request): Promise<Response> {
    const claims = claimsFromRequest(request);
    if (!claims) return json({ error: "missing authenticated cloud claims" }, 401);
    const url = new URL(request.url);
    const [networkID, area, collection, requestID, action, epochText] = url.pathname
      .split("/")
      .filter(Boolean);
    if (networkID !== claims.networkID || area !== "encryption" || collection !== "enrollments") {
      return json({ error: "enrollment namespace mismatch" }, 403);
    }

    try {
      if (request.method === "POST" && !requestID) return await this.#create(request, claims);
      if (request.method === "GET" && requestID === "pending") return this.#pending(claims);
      if (request.method === "DELETE" && requestID && !action) {
        return this.#cancel(requestID, claims);
      }
      if (request.method === "GET" && requestID && !action) {
        return this.#statusResponse(requestID, claims);
      }
      if (requestID && action === "wraps" && epochText) {
        const epoch = positiveInteger(epochText, "wrap epoch");
        if (request.method === "GET") return this.#fetchWrap(requestID, epoch, claims);
        if (request.method === "PUT") {
          return await this.#putWrap(request, requestID, epoch, claims);
        }
      }
      if (requestID && action === "ack" && request.method === "POST") {
        return await this.#acknowledge(request, requestID, claims);
      }
      return json({ error: "not found" }, 404);
    } catch (error) {
      const status =
        typeof error === "object" && error !== null && "status" in error
          ? Number(error.status)
          : 400;
      return json({ error: error instanceof Error ? error.message : String(error) }, status);
    }
  }

  async #create(request: Request, claims: BetaClaims) {
    const body = await requestObject(request);
    exactKeys(body, ["version", "device_id", "recipient"]);
    if (claims.role !== "device" && claims.role !== "approver") {
      throw requestError("enrollment role is not allowed", 403);
    }
    if (body.version !== 1 || body.device_id !== claims.deviceID) {
      throw requestError("enrollment device does not match authenticated device", 403);
    }
    const recipient = await validateRecipient(body.recipient);
    this.#expireUnwrappedPending();
    const existing = this.#rows<EnrollmentRow>(
      "SELECT * FROM agentbus_enrollment WHERE device_id = ? AND key_fingerprint = ?",
      claims.deviceID,
      recipient.key_fingerprint,
    )[0];
    if (existing) return json(this.#status(existing, claims.networkID));

    const pendingForDevice = this.#rows<EnrollmentRow>(
      "SELECT * FROM agentbus_enrollment WHERE device_id = ? AND state = 'pending'",
      claims.deviceID,
    )[0];
    if (pendingForDevice) {
      throw requestError("device already has a pending enrollment", 409);
    }
    const count = Number(
      this.#rows<{ count: number }>("SELECT COUNT(*) AS count FROM agentbus_enrollment")[0]
        ?.count ?? 0,
    );
    if (count >= MAX_ENROLLMENTS) throw requestError("enrollment registry is at capacity", 409);

    const requestID = randomID();
    this.ctx.storage.sql.exec(
      `INSERT INTO agentbus_enrollment
       (request_id, device_id, public_key, key_fingerprint, state, created_at_ms)
       VALUES (?, ?, ?, ?, 'pending', ?)`,
      requestID,
      claims.deviceID,
      recipient.public_key,
      recipient.key_fingerprint,
      Date.now(),
    );
    return json(this.#status(this.#enrollment(requestID), claims.networkID), 201);
  }

  #pending(claims: BetaClaims) {
    this.#requireApprover(claims);
    this.#expireUnwrappedPending();
    return json({
      version: 1,
      enrollments: this.#rows<EnrollmentRow>(
        "SELECT * FROM agentbus_enrollment WHERE state = 'pending' ORDER BY created_at_ms, request_id",
      ).map((row) => this.#status(row, claims.networkID)),
    });
  }

  #statusResponse(requestID: string, claims: BetaClaims) {
    this.#expireUnwrappedPending();
    const row = this.#enrollment(requestID);
    if (row.device_id !== claims.deviceID) this.#requireApprover(claims);
    return json(this.#status(row, claims.networkID));
  }

  async #putWrap(request: Request, requestID: string, epoch: number, claims: BetaClaims) {
    this.#expireUnwrappedPending();
    const target = this.#enrollment(requestID);
    if (target.state !== "pending") throw requestError("enrollment is not pending", 409);
    const body = await requestObject(request);
    exactKeys(body, ["version", "wrap", "possession_proof"]);
    if (body.version !== 1) throw requestError("unsupported wrapped-key request");
    const wrap = validateWrap(body.wrap, requestID, epoch, target, claims.networkID);
    const possessionProof = requiredBase64URL(body.possession_proof, 32, "possession proof");
    const currentEpoch = this.#currentEpoch();
    const bootstrap = currentEpoch === null;

    if (bootstrap) {
      if (claims.role !== "approver" || epoch !== 1 || target.device_id !== claims.deviceID) {
        throw requestError("only the machine approver can bootstrap epoch 1", 403);
      }
      const active = this.#rows<{ count: number }>(
        "SELECT COUNT(*) AS count FROM agentbus_enrollment WHERE state = 'active'",
      )[0]?.count;
      if (Number(active) !== 0) throw requestError("network epoch bootstrap is closed", 409);
    } else {
      if (epoch !== currentEpoch) throw requestError("wrap epoch is not current", 409);
      this.#requireApprover(claims, epoch);
    }

    let immutableConflict = false;
    await this.ctx.storage.transaction(async () => {
      const existing = this.#rows<WrapRow>(
        "SELECT * FROM agentbus_wrapped_key WHERE request_id = ? AND epoch = ?",
        requestID,
        epoch,
      )[0];
      if (existing) {
        if (
          existing.encapsulated_key !== wrap.encapsulated_key ||
          existing.ciphertext !== wrap.ciphertext ||
          existing.possession_proof !== possessionProof
        ) {
          immutableConflict = true;
        }
        return;
      }
      if (bootstrap) {
        this.ctx.storage.sql.exec(
          "INSERT INTO agentbus_network_epoch (singleton, current_epoch) VALUES (1, 1)",
        );
      }
      this.ctx.storage.sql.exec(
        `INSERT INTO agentbus_wrapped_key
         (request_id, epoch, encapsulated_key, ciphertext, possession_proof,
          uploaded_by_device_id, created_at_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?)`,
        requestID,
        epoch,
        wrap.encapsulated_key,
        wrap.ciphertext,
        possessionProof,
        claims.deviceID,
        Date.now(),
      );
    });
    if (immutableConflict) throw requestError("wrapped-key slot is immutable", 409);
    return json(this.#status(this.#enrollment(requestID), claims.networkID));
  }

  #fetchWrap(requestID: string, epoch: number, claims: BetaClaims) {
    this.#requireEnrollmentDevice(claims);
    this.#expireUnwrappedPending();
    const target = this.#enrollment(requestID);
    if (target.device_id !== claims.deviceID)
      throw requestError("wrapped key recipient mismatch", 403);
    const wrap = this.#rows<WrapRow>(
      "SELECT * FROM agentbus_wrapped_key WHERE request_id = ? AND epoch = ?",
      requestID,
      epoch,
    )[0];
    if (!wrap) throw requestError("wrapped content key not found", 404);
    return json(wrappedContentKey(claims.networkID, target, wrap));
  }

  async #acknowledge(request: Request, requestID: string, claims: BetaClaims) {
    this.#requireEnrollmentDevice(claims);
    this.#expireUnwrappedPending();
    const target = this.#enrollment(requestID);
    if (target.device_id !== claims.deviceID)
      throw requestError("acknowledgement device mismatch", 403);
    const body = (await requestObject(request)) as unknown as PossessionAcknowledgementV1;
    exactKeys(body as unknown as Record<string, unknown>, [
      "version",
      "network_id",
      "epoch",
      "enrollment_request_id",
      "recipient_device_id",
      "recipient_key_fingerprint",
      "proof",
    ]);
    const epoch = positiveInteger(body.epoch, "acknowledgement epoch");
    if (
      body.version !== 1 ||
      body.network_id !== claims.networkID ||
      body.enrollment_request_id !== requestID ||
      body.recipient_device_id !== target.device_id ||
      body.recipient_key_fingerprint !== target.key_fingerprint ||
      body.proof?.algorithm !== POSSESSION_PROOF_ALGORITHM
    ) {
      throw requestError("acknowledgement context mismatch", 403);
    }
    if (!isRecord(body.proof)) throw requestError("acknowledgement proof is required");
    exactKeys(body.proof, ["algorithm", "value"]);
    const proof = requiredBase64URL(body.proof.value, 32, "acknowledgement proof");
    const wrap = this.#rows<WrapRow>(
      "SELECT * FROM agentbus_wrapped_key WHERE request_id = ? AND epoch = ?",
      requestID,
      epoch,
    )[0];
    if (!wrap || !constantTimeEqual(proof, wrap.possession_proof)) {
      throw requestError("content-key possession proof failed", 403);
    }

    await this.ctx.storage.transaction(async () => {
      this.ctx.storage.sql.exec(
        `INSERT INTO agentbus_enrollment_ack (request_id, epoch, acknowledged_at_ms)
         VALUES (?, ?, ?) ON CONFLICT(request_id, epoch) DO NOTHING`,
        requestID,
        epoch,
        Date.now(),
      );
      this.ctx.storage.sql.exec(
        `UPDATE agentbus_enrollment
         SET state = 'active', activated_at_ms = ?, revoked_at_ms = NULL
         WHERE request_id = ? AND state = 'pending'`,
        Date.now(),
        requestID,
      );
    });
    return json(this.#status(this.#enrollment(requestID), claims.networkID));
  }

  #cancel(requestID: string, claims: BetaClaims) {
    requiredBase64URL(requestID, 16, "enrollment request id");
    this.#requireApprover(claims);
    this.#expireUnwrappedPending();
    const target = this.#rows<EnrollmentRow>(
      "SELECT * FROM agentbus_enrollment WHERE request_id = ?",
      requestID,
    )[0];
    if (!target) return new Response(null, { status: 204 });
    const wraps = Number(
      this.#rows<{ count: number }>(
        "SELECT COUNT(*) AS count FROM agentbus_wrapped_key WHERE request_id = ?",
        requestID,
      )[0]?.count ?? 0,
    );
    const acknowledgements = Number(
      this.#rows<{ count: number }>(
        "SELECT COUNT(*) AS count FROM agentbus_enrollment_ack WHERE request_id = ?",
        requestID,
      )[0]?.count ?? 0,
    );
    if (target.state !== "pending" || wraps !== 0 || acknowledgements !== 0) {
      throw requestError("enrollment can no longer be cancelled", 409);
    }
    this.ctx.storage.sql.exec("DELETE FROM agentbus_enrollment WHERE request_id = ?", requestID);
    return new Response(null, { status: 204 });
  }

  /**
   * Only a key-holding device credential may act on an enrollment. A machine's
   * approver and writer tokens share a deviceID, so matching `device_id` alone
   * would let a stolen writer token pull the HPKE-wrapped content key for the
   * machine it writes for. A writer holds no recipient private key and has no
   * business on this path.
   */
  #requireEnrollmentDevice(claims: BetaClaims) {
    if (claims.role !== "device" && claims.role !== "approver") {
      throw requestError("enrollment role is not allowed", 403);
    }
  }

  #requireApprover(claims: BetaClaims, epoch = this.#currentEpoch()) {
    if (claims.role !== "approver" || epoch === null) {
      throw requestError("active encryption approver required", 403);
    }
    const active = this.#rows<{ count: number }>(
      `SELECT COUNT(*) AS count
       FROM agentbus_enrollment e
       JOIN agentbus_enrollment_ack a ON a.request_id = e.request_id
       WHERE e.device_id = ? AND e.state = 'active' AND a.epoch = ?`,
      claims.deviceID,
      epoch,
    )[0]?.count;
    if (Number(active) !== 1) throw requestError("active encryption approver required", 403);
  }

  #status(row: EnrollmentRow, networkID: string): EncryptionEnrollmentStatusV1 {
    const wrappedEpochs = this.#rows<{ epoch: number }>(
      "SELECT epoch FROM agentbus_wrapped_key WHERE request_id = ? ORDER BY epoch",
      row.request_id,
    ).map(({ epoch }) => Number(epoch));
    const acknowledgedEpochs = this.#rows<{ epoch: number }>(
      "SELECT epoch FROM agentbus_enrollment_ack WHERE request_id = ? ORDER BY epoch",
      row.request_id,
    ).map(({ epoch }) => Number(epoch));
    const currentEpoch = this.#currentEpoch();
    const base = {
      version: 1 as const,
      network_id: networkID,
      enrollment_request_id: row.request_id,
      recipient_device_id: row.device_id,
      recipient: {
        version: 1 as const,
        algorithm: X25519_ALGORITHM,
        public_key: row.public_key,
        key_fingerprint: row.key_fingerprint,
      },
      wrapped_epochs: wrappedEpochs,
      acknowledged_epochs: acknowledgedEpochs,
    };
    if (row.state === "active") {
      if (currentEpoch === null) throw new Error("active enrollment has no current epoch");
      return {
        ...base,
        state: "active",
        current_epoch: currentEpoch,
        activated_at_ms: row.activated_at_ms ?? undefined,
      };
    }
    if (row.state === "revoked") {
      return {
        ...base,
        state: "revoked",
        current_epoch: currentEpoch,
        revoked_at_ms: row.revoked_at_ms ?? Date.now(),
        successor_key_fingerprint: row.successor_key_fingerprint ?? undefined,
      };
    }
    return { ...base, state: "pending", current_epoch: currentEpoch };
  }

  #currentEpoch() {
    const row = this.#rows<{ current_epoch: number }>(
      "SELECT current_epoch FROM agentbus_network_epoch WHERE singleton = 1",
    )[0];
    return row ? Number(row.current_epoch) : null;
  }

  #enrollment(requestID: string) {
    const row = this.#rows<EnrollmentRow>(
      "SELECT * FROM agentbus_enrollment WHERE request_id = ?",
      requestID,
    )[0];
    if (!row) throw requestError("enrollment_not_found", 404);
    return row;
  }

  #expireUnwrappedPending() {
    const cutoff = Date.now() - UNWRAPPED_PENDING_TTL_MS;
    this.ctx.storage.sql.exec(
      `DELETE FROM agentbus_enrollment
       WHERE state = 'pending' AND created_at_ms < ?
         AND NOT EXISTS (
           SELECT 1 FROM agentbus_wrapped_key w
           WHERE w.request_id = agentbus_enrollment.request_id
         )`,
      cutoff,
    );
  }

  #rows<Row extends Record<string, SqlStorageValue>>(query: string, ...bindings: unknown[]) {
    return this.ctx.storage.sql.exec<Row>(query, ...bindings).toArray();
  }
}

export function claimsFromRequest(request: Request): BetaClaims | null {
  try {
    const encoded = request.headers.get(CLOUD_CLAIMS_HEADER);
    if (!encoded) return null;
    const value = JSON.parse(decodeURIComponent(encoded)) as BetaClaims;
    if (
      typeof value.userID !== "string" ||
      typeof value.networkID !== "string" ||
      typeof value.deviceID !== "string" ||
      !["machine-writer", "device", "approver", "admin"].includes(value.role)
    ) {
      return null;
    }
    return value;
  } catch {
    return null;
  }
}

async function validateRecipient(value: unknown): Promise<X25519RecipientV1> {
  if (!isRecord(value) || value.version !== 1 || value.algorithm !== X25519_ALGORITHM) {
    throw requestError("unsupported enrollment recipient");
  }
  exactKeys(value, ["version", "algorithm", "public_key", "key_fingerprint"]);
  const publicKey = requiredBase64URL(value.public_key, 32, "recipient public key");
  const fingerprint = requiredBase64URL(value.key_fingerprint, 32, "recipient fingerprint");
  const digest = await crypto.subtle.digest("SHA-256", decodeBase64URL(publicKey));
  if (!constantTimeEqual(encodeBase64URL(new Uint8Array(digest)), fingerprint)) {
    throw requestError("recipient key fingerprint mismatch");
  }
  return {
    version: 1,
    algorithm: X25519_ALGORITHM,
    public_key: publicKey,
    key_fingerprint: fingerprint,
  };
}

function validateWrap(
  value: unknown,
  requestID: string,
  epoch: number,
  target: EnrollmentRow,
  networkID: string,
): WrappedContentKeyV1 {
  if (!isRecord(value)) throw requestError("wrapped content key is required");
  exactKeys(value, [
    "version",
    "suite",
    "network_id",
    "epoch",
    "recipient_device_id",
    "recipient_key_fingerprint",
    "enrollment_request_id",
    "encapsulated_key",
    "ciphertext",
  ]);
  const wrap = value as WrappedContentKeyV1;
  if (
    wrap.version !== 1 ||
    wrap.suite !== CONTENT_KEY_WRAP_SUITE ||
    wrap.network_id !== networkID ||
    wrap.epoch !== epoch ||
    wrap.enrollment_request_id !== requestID ||
    wrap.recipient_device_id !== target.device_id ||
    wrap.recipient_key_fingerprint !== target.key_fingerprint
  ) {
    throw requestError("wrapped content key context mismatch");
  }
  requiredBase64URL(wrap.encapsulated_key, 32, "encapsulated key");
  requiredBase64URL(wrap.ciphertext, undefined, "wrapped ciphertext");
  return wrap;
}

function wrappedContentKey(
  networkID: string,
  target: EnrollmentRow,
  wrap: WrapRow,
): WrappedContentKeyV1 {
  return {
    version: 1,
    suite: CONTENT_KEY_WRAP_SUITE,
    network_id: networkID,
    epoch: Number(wrap.epoch),
    recipient_device_id: target.device_id,
    recipient_key_fingerprint: target.key_fingerprint,
    enrollment_request_id: target.request_id,
    encapsulated_key: wrap.encapsulated_key,
    ciphertext: wrap.ciphertext,
  };
}

async function requestObject(request: Request): Promise<Record<string, unknown>> {
  const bytes = await readRequestBytes(request);
  const value = (() => {
    try {
      return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes)) as unknown;
    } catch {
      return null;
    }
  })();
  if (!isRecord(value)) throw requestError("request body must be a JSON object");
  return value;
}

async function readRequestBytes(request: Request) {
  if (!request.body) return new Uint8Array();
  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > MAX_REQUEST_BYTES) {
      await reader.cancel().catch(() => {});
      throw requestError("request body is too large", 413);
    }
    chunks.push(value);
  }
  const bytes = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return bytes;
}

function requiredBase64URL(value: unknown, bytes: number | undefined, label: string) {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]+$/.test(value)) {
    throw requestError(`${label} is not base64url`);
  }
  if (bytes !== undefined && decodeBase64URL(value).byteLength !== bytes) {
    throw requestError(`${label} must be ${bytes} bytes`);
  }
  return value;
}

function decodeBase64URL(value: string) {
  const standard = value.replaceAll("-", "+").replaceAll("_", "/");
  const padded = standard + "=".repeat((4 - (standard.length % 4)) % 4);
  return Uint8Array.from(atob(padded), (character) => character.charCodeAt(0));
}

function encodeBase64URL(value: Uint8Array) {
  let binary = "";
  for (const byte of value) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

function constantTimeEqual(left: string, right: string) {
  const leftBytes = new TextEncoder().encode(left);
  const rightBytes = new TextEncoder().encode(right);
  let difference = leftBytes.length ^ rightBytes.length;
  const length = Math.max(leftBytes.length, rightBytes.length);
  for (let index = 0; index < length; index++) {
    difference |= (leftBytes[index] ?? 0) ^ (rightBytes[index] ?? 0);
  }
  return difference === 0;
}

function randomID() {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return encodeBase64URL(bytes);
}

function exactKeys(value: Record<string, unknown>, allowed: readonly string[]) {
  const actual = Object.keys(value).sort();
  const expected = [...allowed].sort();
  if (actual.length !== expected.length || actual.some((key, index) => key !== expected[index])) {
    throw requestError("request body contains unknown or missing fields");
  }
}

function positiveInteger(value: unknown, label: string) {
  const number = typeof value === "string" && /^\d+$/.test(value) ? Number(value) : value;
  if (!Number.isSafeInteger(number) || Number(number) <= 0) {
    throw requestError(`${label} must be a positive integer`);
  }
  return Number(number);
}

function requestError(message: string, status = 400): Error & { status: number } {
  return Object.assign(new Error(message), { status });
}

function json(value: unknown, status = 200) {
  return Response.json(value, { status, headers: { "cache-control": "no-store" } });
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

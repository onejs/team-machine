import { x25519 } from "@noble/curves/ed25519.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";

import { decodeBase64URL, encodeBase64URL, encodeProtocolContext } from "../encryption/encoding";
import { pinnedMachineKeyBytes, type PinnedMachineKey } from "./capabilityRoute";

// Direct data plane: the phone talks straight to the owning machine for live
// terminal streams and bulky one-off pulls, so those bytes never reach the
// edge. Authorization is a machine-minted, device-bound capability.
//
// Two independent secrets, deliberately:
//
//   1. The grant MAC uses a MACHINE-LOCAL secret. The minting machine is also
//      the only verifier, so a symmetric MAC is sufficient and cheapest. It
//      must NOT be the network content key: every enrolled device holds that,
//      so any device could otherwise mint grants naming another device.
//   2. The possession proof uses static-static X25519 between the device and
//      machine enrollment keys. HPKE seal (orez `wrapContentKey`) cannot serve
//      here — it is anonymous, so any party holding the machine public key
//      could produce one. Static-static DH authenticates the sender.
//
// The Durable Object may relay and cache a grant, but holds neither secret and
// so can neither mint nor redeem one.

export const CAPABILITY_GRANT_VERSION = 1 as const;
export const CAPABILITY_GRANT_SUITE = "HMAC-SHA256-X25519-HKDF-SHA256" as const;
export const CAPABILITY_STREAM_SUITE = "XChaCha20-Poly1305-HKDF-SHA256" as const;

/** Longest a machine may mint a grant for. Live streams re-mint rather than hold. */
export const CAPABILITY_MAX_LIFETIME_MS = 15 * 60 * 1000;
/** Accepted clock skew on a possession proof, each direction. */
export const CAPABILITY_PROOF_SKEW_MS = 60 * 1000;

export type CapabilityMethod = "GET" | "POST" | "WS";

export type CapabilityScopeV1 = {
  readonly methods: readonly CapabilityMethod[];
  readonly path_prefix: string;
};

export type CapabilityGrantV1 = {
  readonly version: typeof CAPABILITY_GRANT_VERSION;
  readonly suite: typeof CAPABILITY_GRANT_SUITE;
  readonly network_id: string;
  readonly epoch: number;
  readonly grant_id: string;
  readonly machine_id: string;
  readonly session_id: string | null;
  readonly scope: CapabilityScopeV1;
  readonly device_key_fingerprint: string;
  readonly issued_at_ms: number;
  readonly expires_at_ms: number;
  readonly nonce: string;
  readonly mac: string;
};

export type CapabilityProofV1 = {
  readonly version: typeof CAPABILITY_GRANT_VERSION;
  readonly grant_id: string;
  readonly method: CapabilityMethod;
  readonly path: string;
  /**
   * The request's query string including its leading "?", or "" if absent.
   *
   * Bound into the proof but deliberately NOT part of scope matching. Direct
   * routes select what they return by query (source kind and byte range, diff
   * scope and turn, commit project), so leaving it unauthenticated lets a
   * hostile relay rewrite those and have the machine return different, still
   * valid, still correctly encrypted content. Scope stays a path prefix.
   */
  readonly query: string;
  /**
   * The request content type, or "" when absent.
   *
   * Bound because it steers how the daemon interprets the body. Forwarding it
   * unauthenticated let a relay change the interpretation of a body the device
   * had already signed.
   */
  readonly content_type: string;
  /**
   * Body byte length, part of the signed transcript.
   *
   * There is deliberately NO separate comparison against the request: a
   * tampered value fails the HMAC because the transcript covers it, and a
   * differing body fails on body_hash. An explicit check would be unreachable,
   * which is the untestable belt-and-suspenders this lane has removed before.
   * It is here because the wire spec transcript includes it, and a
   * spec-conforming peer derives different bytes without it.
   */
  readonly body_length: number;
  readonly body_hash: string;
  /** sha-256 of the exact caller attestation header, when present. */
  readonly caller_authority_hash?: string;
  readonly issued_at_ms: number;
  readonly nonce: string;
  readonly proof: string;
};

// ---------------------------------------------------------------------------
// minting + verification (machine side)
// ---------------------------------------------------------------------------

export function mintCapabilityGrant(options: {
  readonly networkID: string;
  readonly epoch: number;
  readonly grantID: string;
  readonly machineID: string;
  readonly sessionID: string | null;
  readonly scope: CapabilityScopeV1;
  readonly deviceKeyFingerprint: string;
  readonly machineGrantSecret: Uint8Array;
  readonly issuedAtMs: number;
  readonly lifetimeMs: number;
  readonly randomBytes: (length: number) => Uint8Array;
}): CapabilityGrantV1 {
  assertSecret(options.machineGrantSecret, "machine grant secret");
  if (!Number.isSafeInteger(options.issuedAtMs) || options.issuedAtMs <= 0) {
    throw new Error("capability issued_at_ms must be a positive integer");
  }
  if (
    !Number.isSafeInteger(options.lifetimeMs) ||
    options.lifetimeMs <= 0 ||
    options.lifetimeMs > CAPABILITY_MAX_LIFETIME_MS
  ) {
    throw new Error("capability lifetime is out of range");
  }
  const nonce = options.randomBytes(16);
  if (nonce.byteLength !== 16) throw new Error("secure random source returned the wrong length");

  const unsigned = {
    version: CAPABILITY_GRANT_VERSION,
    suite: CAPABILITY_GRANT_SUITE,
    network_id: options.networkID,
    epoch: options.epoch,
    grant_id: options.grantID,
    machine_id: options.machineID,
    session_id: options.sessionID,
    scope: normalizeScope(options.scope),
    device_key_fingerprint: options.deviceKeyFingerprint,
    issued_at_ms: options.issuedAtMs,
    expires_at_ms: options.issuedAtMs + options.lifetimeMs,
    nonce: encodeBase64URL(nonce),
  };
  const mac = hmac(sha256, options.machineGrantSecret, grantSigningContext(unsigned));
  // the finished grant is parsed on the way out, so a malformed field throws
  // here rather than escaping as something a verifier would later reject.
  // encodeProtocolContext length-prefixes every field, so no two distinct
  // grants can share a signing context.
  return parseCapabilityGrant({ ...unsigned, mac: encodeBase64URL(mac) });
}

export function verifyCapabilityGrant(options: {
  readonly grant: CapabilityGrantV1;
  readonly machineGrantSecret: Uint8Array;
  readonly machineID: string;
  /** Machine's current network. A self-consistent grant from another network is still wrong. */
  readonly networkID: string;
  /** Machine's current content-key epoch. Rejects a valid grant from a retired epoch. */
  readonly epoch: number;
  readonly nowMs: number;
}): CapabilityGrantV1 {
  const grant = parseCapabilityGrant(options.grant);
  assertSecret(options.machineGrantSecret, "machine grant secret");
  // nowMs is validated before any comparison: NaN or undefined makes every
  // expiry and skew comparison false, which would accept an expired grant.
  assertTimestamp(options.nowMs, "verification time");
  if (grant.machine_id !== options.machineID) {
    throw new Error("capability grant was minted for a different machine");
  }
  const { mac: _mac, ...unsigned } = grant;
  const expected = hmac(sha256, options.machineGrantSecret, grantSigningContext(unsigned));
  if (!constantTimeEqual(expected, decodeBase64URL(grant.mac, 32))) {
    throw new Error("capability grant signature is invalid");
  }
  // the MAC proves the fields were not altered; it does not prove the grant
  // belongs to the context being served. A machine that reuses one grant
  // secret across networks or epochs would otherwise accept a perfectly valid
  // grant minted for a different one.
  if (grant.network_id !== options.networkID) {
    throw new Error("capability grant was minted for a different network");
  }
  if (grant.epoch !== options.epoch) {
    throw new Error("capability grant was minted for a different epoch");
  }
  // checked only after the MAC, so expiry cannot be probed on a forged grant.
  if (options.nowMs >= grant.expires_at_ms) throw new Error("capability grant has expired");
  if (options.nowMs + CAPABILITY_PROOF_SKEW_MS < grant.issued_at_ms) {
    throw new Error("capability grant is not yet valid");
  }
  return grant;
}

// ---------------------------------------------------------------------------
// possession proof (device signs, machine verifies)
// ---------------------------------------------------------------------------

/**
 * Device side. Takes a `PinnedMachineKey` rather than raw bytes, so the machine
 * key used here has necessarily been checked against the pairing pin.
 *
 * That type is load-bearing. A hostile edge able to substitute this key
 * substitutes a perfectly valid keypair of its own, derives the same proof key
 * and the same stream keys, and reads every terminal stream and bulk pull in
 * the clear. No curve-level check catches it: `@noble/curves` rejects
 * small-order and degenerate keys, closing the all-zero shared-secret vector,
 * but a valid substituted key is indistinguishable from the real one.
 */
export function createCapabilityProof(options: {
  readonly grant: CapabilityGrantV1;
  readonly devicePrivateKey: Uint8Array;
  readonly machineKey: PinnedMachineKey;
  readonly method: CapabilityMethod;
  readonly path: string;
  /** Query string with its leading "?", or "" when absent. */
  readonly query?: string;
  /** Request content type, or "" / omitted when absent. */
  readonly contentType?: string;
  readonly callerAuthority?: string;
  readonly body: Uint8Array;
  readonly issuedAtMs: number;
  readonly randomBytes: (length: number) => Uint8Array;
}): CapabilityProofV1 {
  const grant = parseCapabilityGrant(options.grant);
  assertScopeAllows(grant, options.method, options.path);
  const nonce = options.randomBytes(16);
  if (nonce.byteLength !== 16) throw new Error("secure random source returned the wrong length");

  const callerAuthorityHash = hashCallerAuthority(options.callerAuthority);
  const request = {
    version: CAPABILITY_GRANT_VERSION,
    grant_id: grant.grant_id,
    method: options.method,
    path: options.path,
    query: normalizeQuery(options.query),
    content_type: normalizeContentType(options.contentType),
    body_length: options.body.byteLength,
    body_hash: encodeBase64URL(sha256(options.body)),
    ...(callerAuthorityHash === undefined
      ? {}
      : { caller_authority_hash: callerAuthorityHash }),
    issued_at_ms: options.issuedAtMs,
    nonce: encodeBase64URL(nonce),
  } as const;
  const proofKey = deriveProofKey(
    deviceSharedSecret({
      devicePrivateKey: options.devicePrivateKey,
      machineKey: options.machineKey,
    }),
    grant,
  );
  return {
    ...request,
    proof: encodeBase64URL(hmac(sha256, proofKey, proofSigningContext(grant, request))),
  };
}

export function verifyCapabilityProof(options: {
  readonly grant: CapabilityGrantV1;
  readonly proof: CapabilityProofV1;
  readonly machineGrantSecret: Uint8Array;
  readonly machineID: string;
  readonly networkID: string;
  readonly epoch: number;
  readonly machinePrivateKey: Uint8Array;
  readonly devicePublicKey: Uint8Array;
  readonly method: CapabilityMethod;
  readonly path: string;
  /** Query string with its leading "?", or "" when absent. */
  readonly query?: string;
  /** Request content type, or "" / omitted when absent. */
  readonly contentType?: string;
  readonly callerAuthority?: string;
  readonly body: Uint8Array;
  readonly nowMs: number;
  readonly replayStore: CapabilityReplayStore;
}): void {
  // the grant MAC is verified here rather than left to a separate call the
  // caller must remember: an enrolled device holds a valid device key, so a
  // proof path that trusted an unverified grant would let any device mint
  // itself a wider scope. This also validates nowMs.
  const grant = verifyCapabilityGrant({
    grant: options.grant,
    machineGrantSecret: options.machineGrantSecret,
    machineID: options.machineID,
    networkID: options.networkID,
    epoch: options.epoch,
    nowMs: options.nowMs,
  });
  const proof = parseCapabilityProof(options.proof);

  // the grant names a device fingerprint; the presented key must be that
  // device, or a valid grant could be redeemed by whoever intercepted it.
  if (encodeBase64URL(sha256(options.devicePublicKey)) !== grant.device_key_fingerprint) {
    throw new Error("capability proof device key does not match the grant");
  }
  if (proof.grant_id !== grant.grant_id) throw new Error("capability proof grant mismatch");
  if (proof.method !== options.method || proof.path !== options.path) {
    throw new Error("capability proof does not match the request line");
  }
  if (proof.query !== normalizeQuery(options.query)) {
    throw new Error("capability proof does not match the request query");
  }
  if (proof.content_type !== normalizeContentType(options.contentType)) {
    throw new Error("capability proof does not match the request content type");
  }
  if (proof.body_hash !== encodeBase64URL(sha256(options.body))) {
    throw new Error("capability proof does not match the request body");
  }
  if (proof.caller_authority_hash !== hashCallerAuthority(options.callerAuthority)) {
    throw new Error("capability proof does not match the caller authority");
  }
  assertScopeAllows(grant, options.method, options.path);
  assertTimestamp(proof.issued_at_ms, "proof timestamp");
  if (Math.abs(options.nowMs - proof.issued_at_ms) > CAPABILITY_PROOF_SKEW_MS) {
    throw new Error("capability proof timestamp is outside the accepted window");
  }

  const proofKey = deriveProofKey(
    machineProofSecret(options.machinePrivateKey, options.devicePublicKey),
    grant,
  );
  const expected = hmac(sha256, proofKey, proofSigningContext(grant, proof));
  if (!constantTimeEqual(expected, decodeBase64URL(proof.proof, 32))) {
    throw new Error("capability proof signature is invalid");
  }
  // consumed last: a replayed nonce is only burned once the proof is otherwise
  // valid, so a bad request cannot evict a legitimate one. Scoped by grant.mac
  // so one device cannot burn another device's nonce.
  options.replayStore.consume({
    grantMac: grant.mac,
    nonce: proof.nonce,
    issuedAtMs: proof.issued_at_ms,
    nowMs: options.nowMs,
    replayUntilMs: Math.min(
      grant.expires_at_ms,
      proof.issued_at_ms > Number.MAX_SAFE_INTEGER - CAPABILITY_PROOF_SKEW_MS - 1
        ? Number.MAX_SAFE_INTEGER
        : proof.issued_at_ms + CAPABILITY_PROOF_SKEW_MS + 1,
    ),
  });
}

/** Retention for a seen nonce: the full window a proof can still be replayed in. */
const REPLAY_RETENTION_MS = CAPABILITY_PROOF_SKEW_MS + 1;
/**
 * Cap on remembered nonces. Sized well above any legitimate request rate over
 * the retention window, so reaching it means abuse rather than load.
 */
export const CAPABILITY_REPLAY_CAPACITY = 8192;

/** Retention window callers need when sizing or expiring a durable store. */
export const CAPABILITY_REPLAY_RETENTION_MS = REPLAY_RETENTION_MS;

/**
 * Where spent proof nonces are remembered.
 *
 * This is the injection seam for the machine integration. The in-memory
 * implementation below is correct for one process, and wrong as a machine
 * authority: replay protection is only as wide as the store's lifetime, so a
 * per-process Map silently narrows it to that process and loses everything on
 * restart, while a proof stays valid for its full skew window. A machine that
 * spans a sidecar and a daemon, or that can restart inside that window, needs a
 * durable shared store behind this interface.
 *
 * Two properties any implementation must preserve, both non-obvious and both
 * load-bearing:
 *
 * Entries are keyed by grant identity **and** nonce, never nonce alone. A
 * shared keyspace lets a malicious enrolled device poison a victim: the edge
 * reveals a nonce it observed, the attacker burns it first under its own grant,
 * and the victim's genuine proof is then rejected as a replay.
 *
 * At capacity it must refuse rather than evict. Evicting a live entry to make
 * room is exactly what lets an attacker flush the table and replay what it
 * displaced, trading a denial of service for an authentication bypass.
 *
 * `consume` is synchronous because it sits inside proof verification, which is
 * one enforcement path by design. A durable implementation must therefore
 * commit before returning; a machine-local SQLite write does this fine. If a
 * backend needs async I/O, say so rather than deferring the write: this
 * signature has to change deliberately, since making it async ripples through
 * verifyCapabilityProof and authorize.
 */
export type CapabilityReplayStore = {
  /** Throws if this (grant, nonce) pair was already spent. */
  consume(entry: {
    readonly grantMac: string;
    readonly nonce: string;
    readonly issuedAtMs: number;
    /** Verification time, checked against a persisted nondecreasing high-water mark. */
    readonly nowMs: number;
    /** First millisecond at which this proof cannot pass verification again. */
    readonly replayUntilMs: number;
  }): void;
  /**
   * Drops spent-nonce entries past CAPABILITY_REPLAY_RETENTION_MS. Safe to call
   * on a timer.
   *
   * This governs REPLAY state only. One object may implement both this and
   * `CapabilityGrantLedger`, and then it has a single `prune`, but the two
   * retentions are an order of magnitude apart: spent nonces expire after
   * at most CAPABILITY_REPLAY_RETENTION_MS (60.001s after issuance) while minted-grant records must
   * survive CAPABILITY_MAX_LIFETIME_MS (15m). A combined implementation that
   * applies this window to its grant records would expire them at about 60s, and a
   * command retried after that would mint a second live grant, which is exactly
   * what the ledger exists to prevent.
   */
  prune(nowMs: number): void;
};

/**
 * In-memory `CapabilityReplayStore`. Correct for a single process and for
 * tests; see the interface above for why it must not be the machine authority.
 */
export class CapabilityReplayGuard implements CapabilityReplayStore {
  private readonly seen = new Map<string, number>();
  private highWaterMs = 0;

  consume(options: {
    /** Authenticated grant identity. Use grant.mac; it covers every field. */
    readonly grantMac: string;
    readonly nonce: string;
    readonly issuedAtMs: number;
    readonly nowMs: number;
    readonly replayUntilMs: number;
  }): void {
    assertTimestamp(options.issuedAtMs, "proof timestamp");
    assertReplayClock(options.nowMs, options.replayUntilMs);
    this.advanceClock(options.nowMs);
    this.deleteExpired(options.nowMs);
    const key = `${options.grantMac}:${options.nonce}`;
    if (this.seen.has(key)) throw new Error("capability proof nonce was already used");
    if (this.seen.size >= CAPABILITY_REPLAY_CAPACITY) {
      throw new Error("capability replay guard is at capacity");
    }
    this.seen.set(key, options.replayUntilMs);
  }

  /** Drops entries past the retention window. Safe to call on a timer. */
  prune(nowMs: number): void {
    assertTimestamp(nowMs, "capability replay clock");
    this.advanceClock(nowMs);
    this.deleteExpired(nowMs);
  }

  get size(): number {
    return this.seen.size;
  }

  private advanceClock(nowMs: number) {
    if (nowMs < this.highWaterMs) throw new Error("capability verification clock moved backward");
    this.highWaterMs = nowMs;
  }

  private deleteExpired(nowMs: number) {
    for (const [key, replayUntilMs] of this.seen) {
      if (replayUntilMs <= nowMs) this.seen.delete(key);
    }
  }
}

function assertReplayClock(nowMs: number, replayUntilMs: number): void {
  assertTimestamp(nowMs, "capability replay clock");
  assertTimestamp(replayUntilMs, "capability replay deadline");
  if (replayUntilMs <= nowMs) throw new Error("capability replay deadline has passed");
}

// ---------------------------------------------------------------------------
// stream keys
// ---------------------------------------------------------------------------

/**
 * Per-stream keys hang off the grant's DH secret, never the network content
 * key: a leaked terminal-stream key must not open stored history. Direction is
 * bound into the derivation so the two halves of a duplex stream never share a
 * key, which would make their nonce spaces collide.
 */
export function deriveStreamKey(options: {
  readonly sharedSecret: Uint8Array;
  readonly grant: CapabilityGrantV1;
  readonly streamID: string;
  readonly direction: "machine-to-device" | "device-to-machine";
}): Uint8Array {
  const grant = parseCapabilityGrant(options.grant);
  if (!identifier(options.streamID, 128)) throw new Error("invalid stream id");
  return hkdf(
    sha256,
    options.sharedSecret,
    encodeProtocolContext("agentbus-capability-stream-salt-v1", [
      // see proofSigningContext: the MAC is the complete grant identity, and
      // without it two same-grant_id grants derive the same stream key.
      grant.mac,
      grant.network_id,
      grant.epoch,
      grant.grant_id,
      options.streamID,
    ]),
    encodeProtocolContext("agentbus-capability-stream-info-v1", [options.direction]),
    32,
  );
}

/**
 * Device side of the DH, and the ONLY exported way into X25519 from this
 * module. It demands a `PinnedMachineKey`, whose bytes are readable only if the
 * handle came from pinned pairing verification.
 *
 * There is deliberately no exported raw-key counterpart. An earlier version
 * exported a machine-side `machineSharedSecret(machinePrivateKey,
 * devicePublicKey)`, which looked safe because its parameter names described
 * the machine's trust context. It was not: both parameters are `Uint8Array`, so
 * device code could call it with a device private key and an unverified
 * route key and get the attacker's shared secret, with no cast and no type
 * error. Parameter names are documentation; only types and runtime checks are
 * enforcement. The machine's own DH now lives in `machineProofKey` below, which
 * is module-private and reachable only through verification.
 */
export function deviceSharedSecret(options: {
  readonly devicePrivateKey: Uint8Array;
  readonly machineKey: PinnedMachineKey;
}): Uint8Array {
  return x25519.getSharedSecret(options.devicePrivateKey, pinnedMachineKeyBytes(options.machineKey));
}

// ---------------------------------------------------------------------------
// parsing
// ---------------------------------------------------------------------------

export function parseCapabilityGrant(value: unknown): CapabilityGrantV1 {
  const body = object(value, "capability grant");
  exactKeys(body, [
    "version",
    "suite",
    "network_id",
    "epoch",
    "grant_id",
    "machine_id",
    "session_id",
    "scope",
    "device_key_fingerprint",
    "issued_at_ms",
    "expires_at_ms",
    "nonce",
    "mac",
  ]);
  if (
    body.version !== CAPABILITY_GRANT_VERSION ||
    body.suite !== CAPABILITY_GRANT_SUITE ||
    !identifier(body.network_id, 128) ||
    !positiveInteger(body.epoch) ||
    !identifier(body.grant_id, 256) ||
    !identifier(body.machine_id, 128) ||
    !(body.session_id === null || identifier(body.session_id, 256)) ||
    !base64url(body.device_key_fingerprint, { bytes: 32 }) ||
    !positiveInteger(body.issued_at_ms) ||
    !positiveInteger(body.expires_at_ms) ||
    !base64url(body.nonce, { bytes: 16 }) ||
    !base64url(body.mac, { bytes: 32 })
  ) {
    throw new Error("invalid capability grant");
  }
  const expires = Number(body.expires_at_ms);
  const issued = Number(body.issued_at_ms);
  if (expires <= issued || expires - issued > CAPABILITY_MAX_LIFETIME_MS) {
    throw new Error("capability grant lifetime is out of range");
  }
  return { ...body, scope: normalizeScope(body.scope) } as CapabilityGrantV1;
}

export function parseCapabilityProof(value: unknown): CapabilityProofV1 {
  const body = object(value, "capability proof");
  exactKeys(body, [
    "version",
    "grant_id",
    "method",
    "path",
    "query",
    "content_type",
    "body_length",
    "body_hash",
    ...(Object.hasOwn(body, "caller_authority_hash")
      ? ["caller_authority_hash"]
      : []),
    "issued_at_ms",
    "nonce",
    "proof",
  ]);
  if (
    body.version !== CAPABILITY_GRANT_VERSION ||
    !identifier(body.grant_id, 256) ||
    !capabilityMethod(body.method) ||
    !capabilityPath(body.path) ||
    !capabilityQuery(body.query) ||
    !capabilityContentType(body.content_type) ||
    !(Number.isSafeInteger(body.body_length) && Number(body.body_length) >= 0) ||
    !base64url(body.body_hash, { bytes: 32 }) ||
    (Object.hasOwn(body, "caller_authority_hash") &&
      !base64url(body.caller_authority_hash, { bytes: 32 })) ||
    !positiveInteger(body.issued_at_ms) ||
    !base64url(body.nonce, { bytes: 16 }) ||
    !base64url(body.proof, { bytes: 32 })
  ) {
    throw new Error("invalid capability proof");
  }
  return body as CapabilityProofV1;
}

function normalizeScope(value: unknown): CapabilityScopeV1 {
  const scope = object(value, "capability scope");
  exactKeys(scope, ["methods", "path_prefix"]);
  if (!Array.isArray(scope.methods) || scope.methods.length === 0 || scope.methods.length > 3) {
    throw new Error("invalid capability scope methods");
  }
  const methods: CapabilityMethod[] = [];
  for (const method of scope.methods) {
    if (!capabilityMethod(method)) throw new Error("invalid capability scope method");
    if (methods.includes(method)) throw new Error("duplicate capability scope method");
    methods.push(method);
  }
  if (!capabilityPath(scope.path_prefix)) throw new Error("invalid capability scope path prefix");
  // sorted so the MAC is computed over one canonical encoding.
  methods.sort();
  return { methods, path_prefix: scope.path_prefix };
}

function assertScopeAllows(grant: CapabilityGrantV1, method: CapabilityMethod, path: string): void {
  if (!grant.scope.methods.includes(method)) {
    throw new Error("capability grant does not allow this method");
  }
  if (!capabilityPath(path)) throw new Error("invalid request path");
  // segment-boundary check: a "/session/abc" prefix must not authorize
  // "/session/abcdef". A "/" prefix is the whole-origin case and would
  // otherwise build "//" and match nothing.
  const boundary = grant.scope.path_prefix === "/" ? "/" : `${grant.scope.path_prefix}/`;
  if (path !== grant.scope.path_prefix && !path.startsWith(boundary)) {
    throw new Error("capability grant does not cover this path");
  }
}

function grantSigningContext(grant: Omit<CapabilityGrantV1, "mac">): Uint8Array {
  return encodeProtocolContext("agentbus-capability-grant-v1", [
    grant.network_id,
    grant.epoch,
    grant.grant_id,
    grant.machine_id,
    grant.session_id ?? "",
    grant.scope.methods.join(","),
    grant.scope.path_prefix,
    grant.device_key_fingerprint,
    grant.issued_at_ms,
    grant.expires_at_ms,
    grant.nonce,
  ]);
}

function hashCallerAuthority(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  if (!/^[A-Za-z0-9_-]{1,16384}$/.test(value)) {
    throw new Error("invalid caller authority header");
  }
  return encodeBase64URL(sha256(new TextEncoder().encode(value)));
}

function proofSigningContext(
  grant: CapabilityGrantV1,
  request: Omit<CapabilityProofV1, "proof">,
): Uint8Array {
  return encodeProtocolContext("agentbus-capability-proof-v1", [
    // grant identity is bound through deriveProofKey, which mixes grant.mac
    // into the HKDF salt: a different grant yields a different key, so the
    // HMAC cannot match. Repeating the mac here adds nothing and cannot be
    // tested independently, so it is deliberately absent.
    grant.network_id,
    grant.epoch,
    grant.grant_id,
    grant.machine_id,
    grant.device_key_fingerprint,
    // carrier semantics, spec section 1 field 6. Present for byte-compatibility
    // with a spec-conforming peer, NOT for distinguishing power: it is a pure
    // function of method, which is bound on the next line, so no mutation of
    // this line changes behaviour and no test can isolate it. Kept because an
    // implementation/spec divergence fails silently and totally, the same
    // reasoning that keeps body_length here.
    request.method === "WS" ? "ws:agentbus.v1" : "http",
    request.method,
    request.path,
    request.query,
    request.content_type,
    request.body_length,
    request.body_hash,
    request.issued_at_ms,
    request.nonce,
    // absence has its own transcript; an unsigned header must never attach to it.
    ...(request.caller_authority_hash === undefined
      ? []
      : [request.caller_authority_hash]),
  ]);
}

/**
 * Machine side of the DH, module-private on purpose. The device public key
 * comes from the machine's own enrollment registry, which is local and already
 * trusted, so there is nothing to pin against; but exporting it would hand
 * device code a raw-key DH entry point again. See deviceSharedSecret.
 */
function machineProofSecret(machinePrivateKey: Uint8Array, devicePublicKey: Uint8Array): Uint8Array {
  return x25519.getSharedSecret(machinePrivateKey, devicePublicKey);
}

function deriveProofKey(sharedSecret: Uint8Array, grant: CapabilityGrantV1): Uint8Array {
  return hkdf(
    sha256,
    sharedSecret,
    encodeProtocolContext("agentbus-capability-proof-salt-v1", [
      // see proofSigningContext: the MAC is the complete grant identity.
      grant.mac,
      grant.network_id,
      grant.epoch,
      grant.grant_id,
    ]),
    encodeProtocolContext("agentbus-capability-proof-info-v1", []),
    32,
  );
}

function constantTimeEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let difference = 0;
  for (let index = 0; index < a.length; index++) difference |= a[index] ^ b[index];
  return difference === 0;
}

function assertSecret(secret: Uint8Array, label: string): void {
  if (secret.byteLength !== 32) throw new Error(`${label} must be 32 bytes`);
}

/**
 * Every time comparison here is a `<`, `>=` or `Math.abs(...)`, and all of
 * those are false against NaN or undefined. An unvalidated clock therefore
 * fails open: an expired grant sails through every check. Validate first.
 */
function assertTimestamp(value: number, label: string): void {
  if (!Number.isSafeInteger(value) || value <= 0) {
    throw new Error(`${label} must be a positive safe integer`);
  }
}

function capabilityMethod(value: unknown): value is CapabilityMethod {
  return value === "GET" || value === "POST" || value === "WS";
}

/** Canonical form: "" or a "?"-prefixed RFC 3986 query, with no fragment. */
function normalizeQuery(value: string | undefined): string {
  const query = value ?? "";
  if (!capabilityQuery(query)) throw new Error("invalid request query");
  return query;
}

/** Absent, or one visible-ASCII field value. No normalization: exact match only. */
function normalizeContentType(value: string | undefined): string {
  const contentType = value ?? "";
  if (!capabilityContentType(contentType)) throw new Error("invalid request content type");
  return contentType;
}

function capabilityContentType(value: unknown): value is string {
  if (typeof value !== "string") return false;
  if (value === "") return true;
  // no leading/trailing whitespace, no commas (which would imply a list), no
  // control bytes. Case and parameters are NOT normalized, so the bound value
  // is exactly what the daemon will see.
  return (
    value.length <= 256 &&
    value.trim() === value &&
    !value.includes(",") &&
    /^[\x21-\x7e]+$/.test(value)
  );
}

function capabilityQuery(value: unknown): value is string {
  if (typeof value !== "string") return false;
  if (value === "") return true;
  return (
    value.startsWith("?") &&
    value.length <= 2048 &&
    !value.includes("#") &&
    /^\?[A-Za-z0-9._~:/?\[\]@!$&'()*+,;=%-]*$/.test(value)
  );
}

function capabilityPath(value: unknown): value is string {
  if (
    typeof value !== "string" ||
    !value.startsWith("/") ||
    value.length > 8_704 ||
    value.includes("..") ||
    value.includes("//") ||
    value.includes("?") ||
    value.includes("#") ||
    !/^[A-Za-z0-9._:/%~-]+$/.test(value) ||
    /%(?:2e|2f|5c|00)/i.test(value)
  ) {
    return false;
  }
  try {
    for (const segment of value.split("/")) {
      const decoded = decodeURIComponent(segment);
      if (
        decoded === "." ||
        decoded === ".." ||
        decoded.includes("/") ||
        decoded.includes("\\") ||
        /[\u0000-\u001f\u007f]/.test(decoded)
      ) {
        return false;
      }
    }
    return true;
  } catch {
    return false;
  }
}

function identifier(value: unknown, maximum: number): value is string {
  return (
    typeof value === "string" &&
    value.length >= 1 &&
    value.length <= maximum &&
    /^[A-Za-z0-9._:-]+$/.test(value)
  );
}

function positiveInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) > 0;
}

function base64url(value: unknown, options: { bytes?: number }): value is string {
  if (typeof value !== "string") return false;
  try {
    decodeBase64URL(value, options.bytes);
    return true;
  } catch {
    return false;
  }
}

function object(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error(`${label} must be an object`);
  }
  return value as Record<string, unknown>;
}

function exactKeys(value: Record<string, unknown>, expected: readonly string[]): void {
  const actual = Object.keys(value).sort();
  const wanted = [...expected].sort();
  if (actual.length !== wanted.length || actual.some((key, index) => key !== wanted[index])) {
    throw new Error("capability message contains forbidden fields");
  }
}

import {
  CAPABILITY_MAX_LIFETIME_MS,
  type CapabilityReplayStore,
  mintCapabilityGrant,
  parseCapabilityGrant,
  parseCapabilityProof,
  verifyCapabilityProof,
  type CapabilityGrantV1,
  type CapabilityMethod,
  type CapabilityProofV1,
  type CapabilityScopeV1,
} from "./capabilityGrant";
import { parseStrictJSON } from "./strictJSON";

// Machine side of the direct data plane. The daemon owns both secrets, mints
// grants for enrolled devices, and authorizes each direct request before it
// reaches a terminal stream or a file body.
//
// This exists so there is exactly ONE place a direct request gets authorized.
// Spreading mint and verify across route handlers is how a handler ends up
// checking the grant but forgetting the possession proof, or checking both but
// forgetting the replay guard.

/** Header names for the direct carrier. Values are base64url JSON. */
export const CAPABILITY_GRANT_HEADER = "x-team-machine-capability";
export const CAPABILITY_PROOF_HEADER = "x-team-machine-capability-proof";
export const CAPABILITY_CONTENT_READER_HEADER = "x-team-machine-content-reader";

export type CapabilityAuthorization = {
  readonly grant: CapabilityGrantV1;
  /**
   * The verified proof.
   *
   * Carried so callers can derive the per-request stream context from it. That
   * binding is what stops a relay swapping two legitimately authorized
   * responses under one grant; see capabilityContext.
   */
  readonly proof: CapabilityProofV1;
  readonly deviceKeyFingerprint: string;
  readonly sessionID: string | null;
  /** the exact header authenticated by the possession proof. */
  readonly callerAuthority?: string;
  /**
   * The exact bytes that were hashed into the possession proof.
   *
   * Handlers MUST act on this, never on the buffer they passed in. The proof
   * binds a body hash, but a caller-held `Uint8Array` is mutable and may be a
   * different buffer by the time the handler reads it, so returning the
   * verified copy is what makes the binding mean anything downstream.
   */
  readonly body: Uint8Array;
};

/**
 * Looks up an enrolled device's X25519 public key by fingerprint.
 *
 * Machine-local and already trusted: this is the daemon's own enrollment
 * registry, not anything the edge supplies. Returning undefined for an unknown
 * fingerprint is how a revoked or never-enrolled device gets refused.
 */
export type EnrolledDeviceLookup = (keyFingerprint: string) => Uint8Array | undefined;

export type CapabilityMachineConfig = {
  readonly machineID: string;
  readonly networkID: string;
  readonly epoch: number;
  /** Machine-local HMAC secret. Never the network content key. */
  readonly grantSecret: Uint8Array;
  readonly machinePrivateKey: Uint8Array;
  readonly lookupDevice: EnrolledDeviceLookup;
  readonly now: () => number;
  readonly randomBytes: (length: number) => Uint8Array;
  /**
   * Shared replay state for this machine. REQUIRED, and required to be the
   * same store everywhere.
   *
   * Replay protection is only as wide as the guard's lifetime. A guard created
   * per authorizer, per route, or per request remembers nothing across the
   * 60s window a proof stays valid in, so the same proof is accepted once by
   * each instance. Constructing a second authorizer for the same machine
   * without passing this same guard silently resets replay protection, which
   * is why it is injected rather than defaulted.
   *
   * A machine spanning processes or surviving restarts within the proof window
   * needs a durable implementation here, not the in-memory CapabilityReplayGuard.
   * See CapabilityReplayStore.
   */
  readonly replayStore: CapabilityReplayStore;
  /**
   * Idempotence record for minted grants, keyed by cloud command id. REQUIRED
   * and required to be durable on a real machine; see CapabilityGrantLedger.
   */
  readonly grantLedger: CapabilityGrantLedger;
};

/**
 * The single authorization point for a machine's direct requests.
 *
 * Constructing more than one is safe only if they share `config.replayStore`;
 * that state deliberately lives outside the authorizer so a second instance
 * cannot quietly start with an empty view of which nonces have been spent.
 */
export class CapabilityAuthorizer {
  constructor(private readonly config: CapabilityMachineConfig) {
    if (config.grantSecret.byteLength !== 32) {
      throw new Error("machine grant secret must be 32 bytes");
    }
    if (config.machinePrivateKey.byteLength !== 32) {
      throw new Error("machine private key must be 32 bytes");
    }
  }

  /**
   * Mints a grant for an enrolled device, idempotently per cloud command.
   *
   * Idempotence is required, not a nicety. The daemon flow is apply command ->
   * write applied-ledger -> ack the edge, so a ledger write that throws after
   * minting leaves the command to be retried. Minting again would produce a
   * *different* valid grant, because each mint draws a fresh nonce and so gets
   * a different MAC, and grant identity is the MAC. Two independently valid
   * grants for one logical command means revoking the one you know about
   * leaves the other live until it expires.
   *
   * So the first grant for a command id is recorded and returned forever after.
   */
  mint(options: {
    /** Cloud command id. The idempotence key; retries of one command reuse it. */
    readonly commandID: string;
    readonly grantID: string;
    readonly deviceKeyFingerprint: string;
    readonly sessionID: string | null;
    readonly scope: CapabilityScopeV1;
    readonly lifetimeMs: number;
  }): CapabilityGrantV1 {
    if (!identifier(options.commandID)) throw new Error("invalid cloud command id");
    if (!this.config.lookupDevice(options.deviceKeyFingerprint)) {
      throw new Error("capability requested for a device that is not enrolled");
    }

    const recorded = this.config.grantLedger.get(options.commandID);
    if (recorded) {
      // a retry must not quietly hand back a grant for different terms. If the
      // request changed, the caller reused a command id for a new intent,
      // which is a bug on their side, not something to paper over.
      assertMatchesRequest(recorded, options);
      return recorded;
    }

    const minted = mintCapabilityGrant({
      networkID: this.config.networkID,
      epoch: this.config.epoch,
      grantID: options.grantID,
      machineID: this.config.machineID,
      sessionID: options.sessionID,
      scope: options.scope,
      deviceKeyFingerprint: options.deviceKeyFingerprint,
      machineGrantSecret: this.config.grantSecret,
      issuedAtMs: this.config.now(),
      lifetimeMs: options.lifetimeMs,
      randomBytes: this.config.randomBytes,
    });
    // putIfAbsent returns the winner, so two concurrent mints for one command
    // cannot both escape. The loser's grant was never handed out, so dropping
    // it costs nothing.
    return this.config.grantLedger.putIfAbsent(options.commandID, minted);
  }

  /**
   * Authorizes one direct request. Throws on any failure; a caller that does
   * not catch gets no authorization object, so there is no way to proceed on a
   * failed check by ignoring a return value.
   *
   * The returned `body` is the verified copy, and the handler must act on that
   * rather than on the buffer it passed in.
   */
  authorize(options: {
    readonly headers: CapabilityHeaders;
    readonly method: CapabilityMethod;
    readonly path: string;
    /**
     * Query string with its leading "?", or "" when absent.
     *
     * Bound into the proof, because direct routes select what they return by
     * query. Not part of scope matching, which stays a path prefix.
     */
    readonly query?: string;
    /** Request content type, bound into the proof. See capabilityGrant. */
    readonly contentType?: string;
    readonly body: Uint8Array;
  }): CapabilityAuthorization {
    // copied before it is hashed, so the bytes verified here are the bytes
    // returned to the handler. Hashing the caller's mutable buffer and letting
    // the handler re-read it leaves a window where the two differ.
    const body = options.body.slice();
    const { grant, proof } = decodeCapabilityHeaders(options.headers);
    const devicePublicKey = this.config.lookupDevice(grant.device_key_fingerprint);
    // an unknown fingerprint means revoked or never enrolled. Refused before
    // any crypto, since there is no key to verify against.
    if (!devicePublicKey) throw new Error("capability names a device that is not enrolled");

    const callerAuthority = options.headers.get(CAPABILITY_CONTENT_READER_HEADER) ?? undefined;
    verifyCapabilityProof({
      grant,
      proof,
      machineGrantSecret: this.config.grantSecret,
      machineID: this.config.machineID,
      networkID: this.config.networkID,
      epoch: this.config.epoch,
      machinePrivateKey: this.config.machinePrivateKey,
      devicePublicKey,
      method: options.method,
      path: options.path,
      query: options.query,
      contentType: options.contentType,
      callerAuthority,
      body,
      nowMs: this.config.now(),
      replayStore: this.config.replayStore,
    });

    return {
      grant,
      proof,
      deviceKeyFingerprint: grant.device_key_fingerprint,
      sessionID: grant.session_id,
      callerAuthority,
      body,
    };
  }

  /** Drops replay entries past their retention window. Safe to call on a timer. */
  prune(): void {
    this.config.replayStore.prune(this.config.now());
  }
}

/**
 * Records which grant was minted for which cloud command, so a retried command
 * yields the grant it yielded the first time.
 *
 * The injection seam for the machine integration, alongside
 * `CapabilityReplayStore`. The in-memory implementation below is correct for
 * one process and wrong as a machine authority: a restart between minting and
 * acking the edge loses the record, and the retry mints a second valid grant.
 * Back it with the same durable ledger the daemon uses for applied commands.
 *
 * `putIfAbsent` must be atomic and must return the value that won. Returning
 * void, or writing unconditionally, lets two concurrent mints for one command
 * both produce a live grant, which is the failure this exists to prevent.
 *
 * Entries must be retained at least `CAPABILITY_MAX_LIFETIME_MS`, since a
 * retry any earlier must still return the original grant. After a grant has
 * expired the record is useless and can be dropped.
 */
export type CapabilityGrantLedger = {
  get(commandID: string): CapabilityGrantV1 | undefined;
  /** Atomic insert-if-absent. Returns the stored grant, which may not be `grant`. */
  putIfAbsent(commandID: string, grant: CapabilityGrantV1): CapabilityGrantV1;
};

/**
 * Expiry for grant records, and deliberately NOT the replay retention.
 *
 * One object may implement both this interface and `CapabilityReplayStore`, in
 * which case it has a single `prune`. These records must outlive that window:
 * a grant is valid for up to `CAPABILITY_MAX_LIFETIME_MS`, so a retry any time
 * inside it must still return the original grant, while spent nonces expire
 * after about 60s. A combined store has to expire the two independently.
 */
export const CAPABILITY_GRANT_LEDGER_RETENTION_MS = CAPABILITY_MAX_LIFETIME_MS;

/**
 * In-memory `CapabilityGrantLedger`. Correct for a single process and for
 * tests; see the interface above for why it must not be the machine authority.
 */
export class CapabilityGrantMemo implements CapabilityGrantLedger {
  private readonly minted = new Map<string, CapabilityGrantV1>();

  get(commandID: string): CapabilityGrantV1 | undefined {
    return this.minted.get(commandID);
  }

  putIfAbsent(commandID: string, grant: CapabilityGrantV1): CapabilityGrantV1 {
    const existing = this.minted.get(commandID);
    if (existing) return existing;
    this.minted.set(commandID, grant);
    return grant;
  }

  /** Drops records for grants that have expired and can no longer be retried into. */
  prune(nowMs: number): void {
    for (const [commandID, grant] of this.minted) {
      if (grant.expires_at_ms <= nowMs) this.minted.delete(commandID);
    }
  }

  get size(): number {
    return this.minted.size;
  }
}

function assertMatchesRequest(
  recorded: CapabilityGrantV1,
  request: {
    readonly grantID: string;
    readonly deviceKeyFingerprint: string;
    readonly sessionID: string | null;
    readonly scope: CapabilityScopeV1;
  },
): void {
  const sameScope =
    recorded.scope.path_prefix === request.scope.path_prefix &&
    recorded.scope.methods.length === request.scope.methods.length &&
    [...request.scope.methods].sort().every((method, index) => recorded.scope.methods[index] === method);
  if (
    recorded.grant_id !== request.grantID ||
    recorded.device_key_fingerprint !== request.deviceKeyFingerprint ||
    recorded.session_id !== request.sessionID ||
    !sameScope
  ) {
    throw new Error("cloud command id was reused for a different capability request");
  }
}

function identifier(value: unknown): value is string {
  return typeof value === "string" && value.length >= 1 && value.length <= 256 && /^[A-Za-z0-9._:-]+$/.test(value);
}

export type CapabilityHeaders = {
  get(name: string): string | null | undefined;
};

export function encodeCapabilityHeaders(
  grant: CapabilityGrantV1,
  proof: CapabilityProofV1,
): Record<string, string> {
  return {
    [CAPABILITY_GRANT_HEADER]: encodeHeaderJSON(
      grant,
      "capability grant header",
      GRANT_HEADER_MAX_BYTES,
    ),
    [CAPABILITY_PROOF_HEADER]: encodeHeaderJSON(
      proof,
      "capability proof header",
      PROOF_HEADER_MAX_BYTES,
    ),
  };
}

function decodeCapabilityHeaders(headers: CapabilityHeaders): {
  readonly grant: CapabilityGrantV1;
  readonly proof: CapabilityProofV1;
} {
  const grantHeader = headers.get(CAPABILITY_GRANT_HEADER);
  const proofHeader = headers.get(CAPABILITY_PROOF_HEADER);
  if (!grantHeader || !proofHeader) throw new Error("request is missing capability headers");
  // parsed through the same validators as every other entry point, so a header
  // cannot smuggle a shape the crypto path would not otherwise accept.
  return {
    grant: parseCapabilityGrant(
      decodeHeaderJSON(grantHeader, "capability grant header", GRANT_HEADER_MAX_BYTES),
    ),
    proof: parseCapabilityProof(
      decodeHeaderJSON(proofHeader, "capability proof header", PROOF_HEADER_MAX_BYTES),
    ),
  };
}

/** Per-credential caps from the wire spec, not one shared number. */
const GRANT_HEADER_MAX_BYTES = 4096;
const PROOF_HEADER_MAX_BYTES = 2048;

function encodeHeaderJSON(value: unknown, label: string, maxBytes: number): string {
  const json = JSON.stringify(value);
  const bytes = new TextEncoder().encode(json);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  const encoded = btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  // The wire limits the CREDENTIAL VALUE, not the decoded JSON. Base64url adds
  // roughly one third, so checking the JSON bytes can emit a value our own
  // decoder refuses. Keep encoder and decoder on the same encoded-value cap.
  if (encoded.length > maxBytes) throw new Error(`${label} is too large`);
  return encoded;
}

function decodeHeaderJSON(value: string, label: string, maxBytes: number): unknown {
  if (value.length > maxBytes) throw new Error(`${label} is too large`);
  if (!/^[A-Za-z0-9_-]+$/.test(value)) throw new Error(`${label} is not base64url`);
  const padded = value.replace(/-/g, "+").replace(/_/g, "/");
  let binary: string;
  try {
    binary = atob(padded + "=".repeat((4 - (padded.length % 4)) % 4));
  } catch {
    throw new Error(`${label} is not base64url`);
  }
  const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
  // Reject alternate spellings of the same bytes (`e31`, `e32`, `e33` for
  // canonical `e30`). One authenticated byte string gets exactly one wire form.
  let canonical = "";
  for (const byte of bytes) canonical += String.fromCharCode(byte);
  canonical = btoa(canonical).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  if (canonical !== value) throw new Error(`${label} is not canonical base64url`);
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    throw new Error(`${label} is not valid JSON`);
  }
  try {
    // strict: a reviver cannot detect duplicate member names, because the
    // duplicate is already collapsed by the time it runs. See strictJSON.
    return parseStrictJSON(text);
  } catch {
    throw new Error(`${label} is not valid JSON`);
  }
}

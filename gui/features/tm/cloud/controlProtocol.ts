import { decodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import { isCloudRouteEnvelope } from "../encryption/routeEnvelope";

export const CLOUD_CONTROL_VERSION = 1 as const;
export const CLOUD_COMMAND_SUITE = "XChaCha20-Poly1305-HKDF-SHA256" as const;
export const CLOUD_MACHINE_LEASE_INTERVAL_MS = 45_000;

// spawn carries eight 256KB files; vault saves carry base64 credential envelopes.
export function cloudCommandPayloadMaxBytes(kind: unknown): number {
  return kind === "spawn" || kind === "account-credential-save" ? 4 * 1024 * 1024 : 262_144;
}

export type CloudCommandKind =
  | "task-write"
  | "send"
  | "answer"
  | "command"
  | "spawn"
  | "stop"
  | "summarize"
  | "handoff"
  | "respawn"
  | "session-settings"
  | "compact-at"
  | "throttle"
  | "organize"
  | "detach"
  | "move-to-machine"
  | "pause"
  | "session-view"
  | "interrupt"
  | "continue"
  | "worktree-create"
  | "worktree-spawn"
  | "worktree-review"
  | "worktree-adopt"
  | "worktree-release"
  | "worktree-remove"
  | "worktree-authority"
  | "workflow-start"
  | "workflow-status"
  | "machine-rename"
  | "machine-update"
  | "model-setting-save"
  | "speech-config-save"
  | "fleet-policy-append"
  | "account-credential-save"
  | "messenger-post"
  | "agent-stop"
  | "agent-start"
  | "landing-check"
  | "accounts"
  | "account-status"
  | "local-servers-scan"
  | "plugin-action"
  | "capability-request"
  | "machine-capability-request"
  | "fleet-membership"
  | "fleet-membership-install";

/**
 * The lease as it crosses the wire and sits in `cloud_machine_route`.
 *
 * `tunnel_origin` and `tailscale_origins` hold route ENVELOPES, not origins:
 * the machine seals each address with the network content key before the
 * heartbeat leaves it, so the edge stores and forwards opaque strings. Open
 * them with `parseCloudMachineRoute` once decrypted.
 */
export type CloudMachineLeaseV1 = {
  readonly version: 1;
  readonly machine_id: string;
  readonly tunnel_origin: string;
  readonly tailscale_origins: readonly string[];
  readonly machine_public_key: string;
  readonly encryption_key_fingerprint: string;
  readonly interval_ms: number;
  readonly source_head_seq?: number;
  readonly source_sequence_epoch?: number;
  readonly daemon_state?: 'serving' | 'restarting';
};

/** A lease whose envelopes have been opened into real, validated origins. */
export type CloudMachineRouteV1 = Omit<CloudMachineLeaseV1, "tunnel_origin" | "tailscale_origins"> & {
  readonly tunnel_origin: string;
  readonly tailscale_origins: readonly string[];
};

export type CloudSessionRouteV1 = {
  readonly version: 1;
  readonly session_id: string;
  readonly machine_id: string;
  readonly state: "running" | "exited";
};

export type CloudSessionRouteDescriptorV1 = CloudSessionRouteV1 & {
  readonly tunnel_origin: string;
  readonly tailscale_origins: readonly string[];
  readonly machine_public_key: string;
  readonly encryption_key_fingerprint: string;
  readonly online: boolean;
  readonly lease_expires_at_ms: number;
};

export type CloudCommandEnvelopeV1 = {
  readonly version: 1;
  readonly suite: typeof CLOUD_COMMAND_SUITE;
  readonly network_id: string;
  readonly epoch: number;
  readonly issued_at_ms: number;
  readonly expires_at_ms: number;
  readonly command_id: string;
  readonly requesting_device_id: string;
  readonly machine_id: string;
  readonly session_id: string | null;
  readonly kind: CloudCommandKind;
  readonly nonce: string;
  readonly ciphertext: string;
};

export type CloudCommandResultEnvelopeV1 = {
  readonly version: 1;
  readonly suite: typeof CLOUD_COMMAND_SUITE;
  readonly network_id: string;
  readonly epoch: number;
  readonly command_id: string;
  readonly machine_id: string;
  readonly recipient_device_id: string;
  readonly nonce: string;
  readonly ciphertext: string;
};

export type CloudCommandReferenceV1 = Omit<CloudCommandEnvelopeV1, "ciphertext"> & {
  readonly body: string;
};

export type CloudCommandResultReferenceV1 = Omit<CloudCommandResultEnvelopeV1, "ciphertext"> & {
  readonly body: string;
};

export type CloudCommandAcknowledgementReferenceV1 = Omit<CloudCommandAcknowledgementV1, "result"> & {
  readonly result?: CloudCommandResultReferenceV1;
};

export type CloudCommandStoredEnvelopeV1 = CloudCommandEnvelopeV1 | CloudCommandReferenceV1;
export type CloudCommandStoredResultV1 = CloudCommandResultEnvelopeV1 | CloudCommandResultReferenceV1;
export type CloudCommandStoredAcknowledgementV1 = Omit<CloudCommandAcknowledgementV1, "result"> & {
  readonly result?: CloudCommandStoredResultV1;
};

export function parseCloudCommandStoredEnvelope(value: unknown): CloudCommandStoredEnvelopeV1 {
  return hasBodyReference(value) ? parseCloudCommandReference(value) : parseCloudCommandEnvelope(value);
}

export function parseCloudCommandStoredResult(value: unknown): CloudCommandStoredResultV1 {
  return hasBodyReference(value) ? parseCloudCommandResultReference(value) : parseCloudCommandResultEnvelope(value);
}

export function parseCloudCommandStoredAcknowledgement(value: unknown): CloudCommandStoredAcknowledgementV1 {
  const result = value && typeof value === "object" ? (value as { result?: unknown }).result : undefined;
  return hasBodyReference(result) ? parseCloudCommandAcknowledgementReference(value) : parseCloudCommandAcknowledgement(value);
}

function hasBodyReference(value: unknown): boolean {
  return value !== null && typeof value === "object" && Object.hasOwn(value, "body");
}

export const CLOUD_COMMAND_METADATA_MAX_BYTES = 4096;

export type CloudCommandAcknowledgementV1 = {
  readonly version: 1;
  readonly command_id: string;
  readonly status: "applied" | "failed" | "expired";
  readonly result?: CloudCommandResultEnvelopeV1;
  readonly error?: string;
};

export function cloudSessionRouteState(value: unknown): "running" | "exited" {
  // `errored` and `limit_wedged` are parked sessions (failed turn or provider
  // rate/quota wedge): they cannot accept a routed command, so they are
  // coarse-exited here even though the process may still be alive.
  if (value === "exited" || value === "errored" || value === "limit_wedged") return "exited";
  if (value === "running" || value === "thinking" || value === "tool_call" || value === "idle") {
    return "running";
  }
  throw new Error("invalid session route state");
}

export function parseCloudMachineLease(value: unknown): CloudMachineLeaseV1 {
  const body = object(value, "machine lease");
  const hasSourceObservation = body.source_head_seq !== undefined || body.source_sequence_epoch !== undefined;
  exactKeys(body, [
    "version",
    "machine_id",
    "tunnel_origin",
    "tailscale_origins",
    "machine_public_key",
    "encryption_key_fingerprint",
    "interval_ms",
    ...(hasSourceObservation ? ["source_head_seq", "source_sequence_epoch"] : []),
    ...(body.daemon_state !== undefined ? ["daemon_state"] : []),
  ]);
  if (typeof body.machine_public_key !== "string") {
    throw new Error("invalid machine lease");
  }
  const publicKey = decodeBase64URL(body.machine_public_key, 32);
  const intervalMs = body.interval_ms;
  if (
    (hasSourceObservation && (
      !Number.isSafeInteger(body.source_head_seq) || (body.source_head_seq as number) < 0 ||
      !Number.isSafeInteger(body.source_sequence_epoch) || (body.source_sequence_epoch as number) <= 0
    )) ||
    (body.daemon_state !== undefined && body.daemon_state !== 'serving' && body.daemon_state !== 'restarting') ||
    body.version !== CLOUD_CONTROL_VERSION ||
    !identifier(body.machine_id, 128) ||
    !base64url(body.encryption_key_fingerprint, { bytes: 32 }) ||
    fingerprintPublicKey(publicKey) !== body.encryption_key_fingerprint ||
    typeof intervalMs !== "number" ||
    !Number.isSafeInteger(intervalMs) ||
    intervalMs < 1_000 ||
    intervalMs > 10 * 60_000
  ) {
    throw new Error("invalid machine lease");
  }
  // the origins are sealed, so validate the envelope shape here. The addresses
  // themselves are validated in parseCloudMachineRoute, after decryption.
  return {
    version: 1,
    machine_id: body.machine_id,
    tunnel_origin: parseRouteEnvelope(body.tunnel_origin, "machine tunnel"),
    tailscale_origins: parseRouteEnvelopes(body.tailscale_origins, "tailscale"),
    machine_public_key: body.machine_public_key,
    encryption_key_fingerprint: body.encryption_key_fingerprint,
    interval_ms: intervalMs,
    ...(body.daemon_state !== undefined ? { daemon_state: body.daemon_state } : {}),
    ...(hasSourceObservation ? {
      source_head_seq: body.source_head_seq,
      source_sequence_epoch: body.source_sequence_epoch,
    } : {}),
  } as CloudMachineLeaseV1;
}

/**
 * Validates an opened lease. The addresses are checked exactly as they were
 * before they became encrypted, so a machine that decrypts to something that is
 * not a real origin is rejected rather than dialed.
 */
export function parseCloudMachineRoute(value: unknown): CloudMachineRouteV1 {
  const body = object(value, "machine route");
  exactKeys(body, [
    "version",
    "machine_id",
    "tunnel_origin",
    "tailscale_origins",
    "machine_public_key",
    "encryption_key_fingerprint",
    "interval_ms",
  ]);
  if (typeof body.machine_public_key !== "string") {
    throw new Error("invalid machine route");
  }
  const publicKey = decodeBase64URL(body.machine_public_key, 32);
  if (
    body.version !== CLOUD_CONTROL_VERSION ||
    !identifier(body.machine_id, 128) ||
    !base64url(body.encryption_key_fingerprint, { bytes: 32 }) ||
    fingerprintPublicKey(publicKey) !== body.encryption_key_fingerprint ||
    !Number.isSafeInteger(body.interval_ms) ||
    (body.interval_ms as number) < 1_000 ||
    (body.interval_ms as number) > 10 * 60_000
  ) {
    throw new Error("invalid machine route");
  }
  return {
    version: 1,
    machine_id: body.machine_id,
    tunnel_origin: parseHTTPSOrigin(body.tunnel_origin, "machine tunnel"),
    tailscale_origins: parseDirectOrigins(body.tailscale_origins, "tailscale"),
    machine_public_key: body.machine_public_key,
    encryption_key_fingerprint: body.encryption_key_fingerprint,
    interval_ms: body.interval_ms,
  } as CloudMachineRouteV1;
}

function parseRouteEnvelope(value: unknown, label: string): string {
  if (!isCloudRouteEnvelope(value)) throw new Error(`${label} must be a sealed route envelope`);
  return value;
}

function parseRouteEnvelopes(value: unknown, kind: "tailscale"): readonly string[] {
  if (!Array.isArray(value) || value.length > 8) {
    throw new Error(`invalid ${kind} route origins`);
  }
  return value.map((entry) => parseRouteEnvelope(entry, `${kind} route origin`));
}

export function parseCloudSessionRoute(value: unknown): CloudSessionRouteV1 {
  const body = object(value, "session route");
  exactKeys(body, ["version", "session_id", "machine_id", "state"]);
  if (
    body.version !== CLOUD_CONTROL_VERSION ||
    !identifier(body.session_id, 256) ||
    !identifier(body.machine_id, 128)
  ) {
    throw new Error("invalid session route");
  }
  return {
    ...body,
    state: cloudSessionRouteState(body.state),
  } as CloudSessionRouteV1;
}

export function parseCloudSessionRouteDescriptor(value: unknown): CloudSessionRouteDescriptorV1 {
  const body = object(value, "session route descriptor");
  exactKeys(body, [
    "version",
    "session_id",
    "machine_id",
    "state",
    "tunnel_origin",
    "tailscale_origins",
    "machine_public_key",
    "encryption_key_fingerprint",
    "online",
    "lease_expires_at_ms",
  ]);
  if (typeof body.machine_public_key !== "string") {
    throw new Error("invalid session route descriptor");
  }
  const publicKey = decodeBase64URL(body.machine_public_key, 32);
  if (
    body.version !== CLOUD_CONTROL_VERSION ||
    !identifier(body.session_id, 256) ||
    !identifier(body.machine_id, 128) ||
    !base64url(body.encryption_key_fingerprint, { bytes: 32 }) ||
    fingerprintPublicKey(publicKey) !== body.encryption_key_fingerprint ||
    typeof body.online !== "boolean" ||
    !positiveInteger(body.lease_expires_at_ms)
  ) {
    throw new Error("invalid session route descriptor");
  }
  const tunnel = parseHTTPSOrigin(body.tunnel_origin, "machine tunnel");
  return {
    version: 1,
    session_id: body.session_id,
    machine_id: body.machine_id,
    state: cloudSessionRouteState(body.state),
    tunnel_origin: tunnel,
    tailscale_origins: parseDirectOrigins(body.tailscale_origins, "tailscale"),
    machine_public_key: body.machine_public_key,
    encryption_key_fingerprint: body.encryption_key_fingerprint,
    online: body.online,
    lease_expires_at_ms: body.lease_expires_at_ms,
  } as CloudSessionRouteDescriptorV1;
}

export function parseCloudCommandEnvelope(value: unknown): CloudCommandEnvelopeV1 {
  return parseCommandEnvelope(value, false) as CloudCommandEnvelopeV1;
}

export function parseCloudCommandReference(value: unknown): CloudCommandReferenceV1 {
  assertCloudCommandMetadataSize(value);
  return parseCommandEnvelope(value, true) as CloudCommandReferenceV1;
}

function parseCommandEnvelope(value: unknown, reference: boolean) {
  const body = object(value, "command envelope");
  exactKeys(body, [
    "version",
    "suite",
    "network_id",
    "epoch",
    "issued_at_ms",
    "expires_at_ms",
    "command_id",
    "requesting_device_id",
    "machine_id",
    "session_id",
    "kind",
    "nonce",
    reference ? "body" : "ciphertext",
  ]);
  if (
    body.version !== CLOUD_CONTROL_VERSION ||
    body.suite !== CLOUD_COMMAND_SUITE ||
    !identifier(body.network_id, 128) ||
    !positiveInteger(body.epoch) ||
    !positiveInteger(body.issued_at_ms) ||
    !positiveInteger(body.expires_at_ms) ||
    body.expires_at_ms <= body.issued_at_ms ||
    !identifier(body.command_id, 256) ||
    !identifier(body.requesting_device_id, 128) ||
    !identifier(body.machine_id, 128) ||
    !(body.session_id === null || identifier(body.session_id, 256)) ||
    !cloudCommandKind(body.kind) ||
    !base64url(body.nonce, { bytes: 24 }) ||
    !(reference ? bodyDigest(body.body) : base64url(body.ciphertext, { maximumBytes: cloudCommandPayloadMaxBytes(body.kind) + 16, minimumBytes: 16 }))
  ) {
    throw new Error("invalid encrypted command envelope");
  }
  // json object order can change in storage or projection. keep the existing
  // envelope wire order stable before deriving an immutable body reference.
  return {
    version: body.version,
    suite: body.suite,
    network_id: body.network_id,
    epoch: body.epoch,
    issued_at_ms: body.issued_at_ms,
    expires_at_ms: body.expires_at_ms,
    command_id: body.command_id,
    requesting_device_id: body.requesting_device_id,
    machine_id: body.machine_id,
    session_id: body.session_id,
    kind: body.kind,
    nonce: body.nonce,
    ...(reference ? { body: body.body } : { ciphertext: body.ciphertext }),
  };
}

export function parseCloudCommandResultEnvelope(value: unknown): CloudCommandResultEnvelopeV1 {
  return parseResultEnvelope(value, false) as CloudCommandResultEnvelopeV1;
}

export function parseCloudCommandResultReference(value: unknown): CloudCommandResultReferenceV1 {
  assertCloudCommandMetadataSize(value);
  return parseResultEnvelope(value, true) as CloudCommandResultReferenceV1;
}

function parseResultEnvelope(value: unknown, reference: boolean) {
  const body = object(value, "command result envelope");
  exactKeys(body, [
    "version",
    "suite",
    "network_id",
    "epoch",
    "command_id",
    "machine_id",
    "recipient_device_id",
    "nonce",
    reference ? "body" : "ciphertext",
  ]);
  if (
    body.version !== CLOUD_CONTROL_VERSION ||
    body.suite !== CLOUD_COMMAND_SUITE ||
    !identifier(body.network_id, 128) ||
    !positiveInteger(body.epoch) ||
    !identifier(body.command_id, 256) ||
    !identifier(body.machine_id, 128) ||
    !identifier(body.recipient_device_id, 128) ||
    !base64url(body.nonce, { bytes: 24 }) ||
    !(reference ? bodyDigest(body.body) : base64url(body.ciphertext, { maximumBytes: 262_160, minimumBytes: 16 }))
  ) {
    throw new Error("invalid encrypted command result envelope");
  }
  return {
    version: body.version,
    suite: body.suite,
    network_id: body.network_id,
    epoch: body.epoch,
    command_id: body.command_id,
    machine_id: body.machine_id,
    recipient_device_id: body.recipient_device_id,
    nonce: body.nonce,
    ...(reference ? { body: body.body } : { ciphertext: body.ciphertext }),
  };
}

export function parseCloudCommandAcknowledgement(value: unknown): CloudCommandAcknowledgementV1 {
  return parseAcknowledgement(value, false) as CloudCommandAcknowledgementV1;
}

export function parseCloudCommandAcknowledgementReference(value: unknown): CloudCommandAcknowledgementReferenceV1 {
  assertCloudCommandMetadataSize(value);
  return parseAcknowledgement(value, true) as CloudCommandAcknowledgementReferenceV1;
}

export function assertCloudCommandMetadataSize(value: unknown) {
  if (new TextEncoder().encode(JSON.stringify(value)).byteLength > CLOUD_COMMAND_METADATA_MAX_BYTES) {
    throw new Error("cloud command metadata exceeds 4096 bytes");
  }
}

function bodyDigest(value: unknown): value is string {
  return typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
}

function parseAcknowledgement(value: unknown, reference: boolean) {
  const body = object(value, "command acknowledgement");
  const hasResult = Object.hasOwn(body, "result");
  const hasError = Object.hasOwn(body, "error");
  exactKeys(body, [
    "version",
    "command_id",
    "status",
    ...(hasResult ? ["result"] : []),
    ...(hasError ? ["error"] : []),
  ]);
  if (
    body.version !== CLOUD_CONTROL_VERSION ||
    !identifier(body.command_id, 256) ||
    (body.status !== "applied" && body.status !== "failed" && body.status !== "expired") ||
    (body.status !== "applied" && hasResult) ||
    (body.status === "applied" && hasError) ||
    (body.status === "failed" && (!hasError || typeof body.error !== "string" || body.error.length > 4096)) ||
    (body.status === "expired" && hasError)
  ) {
    throw new Error("invalid command acknowledgement");
  }
  return {
    version: 1,
    command_id: body.command_id,
    status: body.status,
    ...(hasResult ? { result: reference ? parseCloudCommandResultReference(body.result) : parseCloudCommandResultEnvelope(body.result) } : {}),
    ...(hasError ? { error: body.error } : {}),
  };
}

function cloudCommandKind(value: unknown): value is CloudCommandKind {
  return [
    "task-write",
    "send",
    "answer",
    "command",
    "spawn",
    "stop",
    "summarize",
    "handoff",
    "respawn",
    "session-settings",
    "compact-at",
    "throttle",
    "organize",
    "detach",
    "move-to-machine",
    "pause",
    "session-view",
    "interrupt",
    "continue",
    "worktree-create",
    "worktree-spawn",
    "worktree-review",
    "worktree-adopt",
    "worktree-release",
    "worktree-remove",
    "worktree-authority",
    "workflow-start",
    "workflow-status",
    "machine-rename",
    "machine-update",
    "model-setting-save",
    "speech-config-save",
    "fleet-policy-append",
    "account-credential-save",
    "messenger-post",
    "agent-stop",
    "agent-start",
    "landing-check",
    "accounts",
    "account-status",
    "local-servers-scan",
    "plugin-action",
    "capability-request",
    "machine-capability-request",
    "fleet-membership",
    "fleet-membership-install",
  ].includes(String(value));
}

export type CloudTaskDelivery = {
  networkID: string
  deviceID: string
  anchorMachineID: string
  machineID: string
}

export const TASK_DELIVERY_ERRORS = {
  identity: 'This task was saved under a different or unverified enrollment. Reopen the task and save it again.',
  owner: 'The owning machine for this task is unavailable. Open the task on its machine and retry.',
  size: 'This task change exceeds the cloud size limit. Shorten the text and save again.',
  invalid: 'This task change could not be prepared. Reopen the task and retry.',
} as const

export class TaskDeliveryError extends Error {
  constructor(readonly reason: keyof typeof TASK_DELIVERY_ERRORS) {
    super(TASK_DELIVERY_ERRORS[reason])
  }
}

export function isTaskWriteMutation(name: unknown): name is string {
  return typeof name === 'string' && /^task\|(create|update|setStatus|assign|link|setSlots)$/.test(name)
}

export function cloudCommandRequiresSession(kind: CloudCommandKind): boolean {
  return [
    "worktree-adopt",
    "worktree-release",
    "worktree-remove",
    "worktree-authority",
    "send",
    "answer",
    "command",
    "stop",
    "summarize",
    "handoff",
    "respawn",
    "session-settings",
    "compact-at",
    "throttle",
    "organize",
    "detach",
    "move-to-machine",
    "pause",
    "session-view",
    "interrupt",
    "continue",
    "workflow-start",
    "workflow-status",
    "capability-request",
  ].includes(kind);
}

export function cloudCommandReturnsResult(kind: CloudCommandKind): boolean {
  return [
    "worktree-adopt",
    "worktree-release",
    "worktree-remove",
    "worktree-authority",
    "spawn",
    "send",
    "answer",
    "summarize",
    "handoff",
    "respawn",
    "session-settings",
    "compact-at",
    "throttle",
    "organize",
    "detach",
    "move-to-machine",
    "pause",
    "session-view",
    "continue",
    "worktree-create",
    "worktree-spawn",
    "worktree-review",
    "workflow-start",
    "workflow-status",
    "machine-rename",
    "machine-update",
    "model-setting-save",
    "speech-config-save",
    "fleet-policy-append",
    "account-credential-save",
    "messenger-post",
    "agent-stop",
    "agent-start",
    "landing-check",
    "accounts",
    "account-status",
    "local-servers-scan",
    "capability-request",
    "machine-capability-request",
    "fleet-membership",
  ].includes(kind);
}

function identifier(value: unknown, maximum: number): value is string {
  return typeof value === "string" && value.length >= 1 && value.length <= maximum && /^[A-Za-z0-9._:-]+$/.test(value);
}

function positiveInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) > 0;
}

function base64url(
  value: unknown,
  options: { bytes?: number; minimumBytes?: number; maximumBytes?: number },
): value is string {
  if (typeof value !== "string") return false;
  try {
    const decoded = decodeBase64URL(value, options.bytes);
    return (
      decoded.byteLength >= (options.minimumBytes ?? 0) &&
      decoded.byteLength <= (options.maximumBytes ?? Number.MAX_SAFE_INTEGER)
    );
  } catch {
    return false;
  }
}

function parseHTTPSOrigin(value: unknown, label: string): string {
  if (typeof value !== "string") throw new Error(`${label} must be an HTTPS origin`);
  let parsed: URL;
  try {
    parsed = new URL(value);
  } catch {
    throw new Error(`${label} must be an HTTPS origin`);
  }
  if (
    parsed.protocol !== "https:" ||
    parsed.username ||
    parsed.password ||
    parsed.pathname !== "/" ||
    parsed.search ||
    parsed.hash
  ) {
    throw new Error(`${label} must be an HTTPS origin`);
  }
  return parsed.origin;
}

function parseDirectOrigins(value: unknown, kind: "lan" | "tailscale"): readonly string[] {
  if (!Array.isArray(value) || value.length > 8) {
    throw new Error(`invalid ${kind} route origins`);
  }
  const origins: string[] = [];
  const seen = new Set<string>();
  for (const raw of value) {
    if (typeof raw !== "string") throw new Error(`invalid ${kind} route origin`);
    let parsed: URL;
    try {
      parsed = new URL(raw);
    } catch {
      throw new Error(`invalid ${kind} route origin`);
    }
    if (
      parsed.protocol !== "http:" ||
      parsed.username ||
      parsed.password ||
      parsed.pathname !== "/" ||
      parsed.search ||
      parsed.hash ||
      !parsed.port
    ) {
      throw new Error(`invalid ${kind} route origin`);
    }
    const hostname = parsed.hostname.toLowerCase();
    if ((kind === "tailscale" && !isTailscaleIPv4(hostname)) || (kind === "lan" && !isPrivateLANHost(hostname))) {
      throw new Error(`invalid ${kind} route origin`);
    }
    const origin = parsed.origin;
    if (!seen.has(origin)) {
      seen.add(origin);
      origins.push(origin);
    }
  }
  return Object.freeze(origins);
}

function isTailscaleIPv4(hostname: string): boolean {
  const octets = ipv4Octets(hostname);
  return !!octets && octets[0] === 100 && (octets[1] & 0xc0) === 0x40;
}

function isPrivateLANHost(hostname: string): boolean {
  if (hostname.endsWith(".local")) return true;
  const octets = ipv4Octets(hostname);
  if (!octets) return false;
  return (
    octets[0] === 10 ||
    (octets[0] === 172 && octets[1] >= 16 && octets[1] <= 31) ||
    (octets[0] === 192 && octets[1] === 168)
  );
}

function ipv4Octets(hostname: string): readonly number[] | undefined {
  const parts = hostname.split(".");
  if (parts.length !== 4) return undefined;
  const octets = parts.map(Number);
  return octets.every(
    (part, index) => Number.isInteger(part) && part >= 0 && part <= 255 && String(part) === parts[index],
  )
    ? octets
    : undefined;
}

function object(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error(`${label} must be an object`);
  }
  return value as Record<string, unknown>;
}

function exactKeys(value: Record<string, unknown>, expected: readonly string[]) {
  const actual = Object.keys(value).sort();
  const wanted = [...expected].sort();
  if (actual.length !== wanted.length || actual.some((key, index) => key !== wanted[index])) {
    throw new Error("control message contains forbidden fields");
  }
}

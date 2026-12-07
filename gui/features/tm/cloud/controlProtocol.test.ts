import { expect, test } from "bun:test";

import {
  decryptCloudCommand,
  decryptCloudCommandResult,
  encryptCloudCommand,
  encryptCloudCommandResult,
} from "../encryption/commandEnvelope";
import { decodeBase64URL, encodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import { decryptCloudRouteOrigin, encryptCloudRouteOrigin } from "../encryption/routeEnvelope";
import {
  cloudSessionRouteState,
  parseCloudCommandEnvelope,
  parseCloudCommandAcknowledgement,
  parseCloudMachineLease,
  parseCloudMachineRoute,
  parseCloudSessionRoute,
  parseCloudSessionRouteDescriptor,
} from "./controlProtocol";

const contentKey = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const randomBytes = (length: number) => Uint8Array.from({ length }, (_, index) => (index * 13 + 7) & 0xff);

const NETWORK_ID = "network-1";

function sealedLease(origins: readonly string[], tunnel = "https://machine.example.com") {
  const publicKey = new Uint8Array(32).fill(3);
  return {
    version: 1 as const,
    machine_id: "machine-1",
    tunnel_origin: encryptCloudRouteOrigin({
      networkID: NETWORK_ID,
      machineID: "machine-1",
      epoch: 1,
      contentKey,
      field: "tunnel",
      index: 0,
      origin: tunnel,
      randomBytes,
    }),
    tailscale_origins: origins.map((origin, index) =>
      encryptCloudRouteOrigin({
        networkID: NETWORK_ID,
        machineID: "machine-1",
        epoch: 1,
        contentKey,
        field: "tailscale",
        index,
        origin,
        randomBytes,
      }),
    ),
    machine_public_key: encodeBase64URL(publicKey),
    encryption_key_fingerprint: fingerprintPublicKey(publicKey),
    interval_ms: 15_000,
  };
}

function openLease(lease: ReturnType<typeof sealedLease>) {
  return parseCloudMachineRoute({
    ...lease,
    tunnel_origin: decryptCloudRouteOrigin({
      networkID: NETWORK_ID,
      machineID: lease.machine_id,
      contentKey,
      field: "tunnel",
      index: 0,
      envelope: lease.tunnel_origin,
    }),
    tailscale_origins: lease.tailscale_origins.map((envelope, index) =>
      decryptCloudRouteOrigin({
        networkID: NETWORK_ID,
        machineID: lease.machine_id,
        contentKey,
        field: "tailscale",
        index,
        envelope,
      }),
    ),
  });
}

test("a sealed lease round-trips to the exact original origins", () => {
  const tailscale = ["http://100.64.1.10:7777", "http://100.64.1.20:7777"];
  const lease = sealedLease(tailscale);

  // the hostname must not survive anywhere in what the edge stores
  expect(JSON.stringify(lease)).not.toContain("machine.example.com");
  expect(JSON.stringify(lease)).not.toContain("100.64.1.10");
  expect(lease.tunnel_origin.startsWith("agentbus-r1.")).toBe(true);

  const opened = openLease(lease);
  expect(opened.tunnel_origin).toBe("https://machine.example.com");
  expect(opened.tailscale_origins).toEqual(tailscale);
});

test("a sealed lease with no tailscale origins round-trips as an empty array", () => {
  const lease = sealedLease([]);
  expect(lease.tailscale_origins).toEqual([]);
  const opened = openLease(lease);
  expect(opened.tailscale_origins).toEqual([]);
  expect(opened.tunnel_origin).toBe("https://machine.example.com");
});

test("a route envelope cannot be moved between machines, fields, or positions", () => {
  const lease = sealedLease(["http://100.64.1.10:7777", "http://100.64.1.20:7777"]);
  const open = (overrides: { machineID?: string; field?: "tunnel" | "tailscale"; index?: number; envelope?: string }) =>
    decryptCloudRouteOrigin({
      networkID: NETWORK_ID,
      machineID: overrides.machineID ?? lease.machine_id,
      contentKey,
      field: overrides.field ?? "tailscale",
      index: overrides.index ?? 0,
      envelope: overrides.envelope ?? lease.tailscale_origins[0],
    });

  expect(open({})).toBe("http://100.64.1.10:7777");
  expect(() => open({ machineID: "machine-2" })).toThrow();
  expect(() => open({ field: "tunnel" })).toThrow();
  expect(() => open({ index: 1 })).toThrow();
  expect(() => open({ envelope: lease.tunnel_origin })).toThrow();
  expect(() =>
    decryptCloudRouteOrigin({
      networkID: "network-2",
      machineID: lease.machine_id,
      contentKey,
      field: "tailscale",
      index: 0,
      envelope: lease.tailscale_origins[0],
    }),
  ).toThrow();
});

test("machine lease requires a valid source head and generation together", () => {
  const lease = sealedLease([]);
  const observed = { ...lease, source_head_seq: 9, source_sequence_epoch: 2 };
  expect(parseCloudMachineLease(observed)).toEqual(observed);
  for (const observation of [
    { source_head_seq: 9 },
    { source_sequence_epoch: 2 },
    { source_head_seq: -1, source_sequence_epoch: 2 },
    { source_head_seq: 9, source_sequence_epoch: 0 },
    { source_head_seq: 1.5, source_sequence_epoch: 2 },
  ]) {
    expect(() => parseCloudMachineLease({ ...lease, ...observation })).toThrow();
  }
});

test("machine lease binds the advertised X25519 key to its fingerprint", () => {
  const lease = sealedLease(["http://100.64.1.10:7777"]);
  expect(parseCloudMachineLease(lease)).toEqual(lease);
  expect(() =>
    parseCloudMachineLease({
      ...lease,
      encryption_key_fingerprint: encodeBase64URL(new Uint8Array(32)),
    }),
  ).toThrow("invalid machine lease");
});

test("the lease refuses a plaintext origin, so an unsealed heartbeat cannot land", () => {
  const lease = sealedLease(["http://100.64.1.10:7777"]);
  expect(() =>
    parseCloudMachineLease({
      ...lease,
      tunnel_origin: "https://machine.example.com",
    }),
  ).toThrow("machine tunnel must be a sealed route envelope");
  expect(() =>
    parseCloudMachineLease({
      ...lease,
      tailscale_origins: ["http://100.64.1.10:7777"],
    }),
  ).toThrow("tailscale route origin must be a sealed route envelope");
});

test("an opened route still validates its addresses as real origins", () => {
  const lease = sealedLease(["http://100.64.1.10:7777"]);
  const opened = openLease(lease);
  expect(() =>
    parseCloudMachineRoute({
      ...opened,
      tunnel_origin: "http://machine.example.com",
    }),
  ).toThrow("machine tunnel must be an HTTPS origin");
  expect(() => parseCloudMachineRoute({ ...opened, tunnel_origin: "not-a-url" })).toThrow(
    "machine tunnel must be an HTTPS origin",
  );
});

test("session route descriptor rejects hostile edge routing fields", () => {
  const publicKey = new Uint8Array(32).fill(3);
  const route = {
    version: 1 as const,
    session_id: "session-1",
    machine_id: "machine-1",
    state: "running" as const,
    tunnel_origin: "https://machine.example.com",
    tailscale_origins: ["http://100.64.1.10:7777"],
    machine_public_key: encodeBase64URL(publicKey),
    encryption_key_fingerprint: fingerprintPublicKey(publicKey),
    online: true,
    lease_expires_at_ms: 100_000,
  };
  expect(parseCloudSessionRouteDescriptor(route)).toEqual(route);
  expect(() =>
    parseCloudSessionRouteDescriptor({
      ...route,
      tunnel_origin: "https://machine.example.com/redirect?token=edge",
    }),
  ).toThrow("HTTPS origin");
  expect(() =>
    parseCloudSessionRouteDescriptor({
      ...route,
      encryption_key_fingerprint: fingerprintPublicKey(new Uint8Array(32).fill(9)),
    }),
  ).toThrow("invalid session route descriptor");
  expect(() =>
    parseCloudSessionRouteDescriptor({
      ...route,
      machine_public_key: [route.machine_public_key],
    }),
  ).toThrow("invalid session route descriptor");
  expect(() =>
    parseCloudSessionRouteDescriptor({
      ...route,
      tunnel_origin: [route.tunnel_origin],
    }),
  ).toThrow("HTTPS origin");
  expect(() =>
    parseCloudSessionRouteDescriptor({
      ...route,
      tailscale_origins: ["http://192.168.1.4:7777"],
    }),
  ).toThrow("invalid tailscale route origin");
  expect(() => parseCloudSessionRouteDescriptor({ ...route, private_title: "secret" })).toThrow("forbidden fields");
});

test("session route state keeps every live daemon state routable", () => {
  for (const state of ["running", "thinking", "tool_call", "idle"]) {
    expect(cloudSessionRouteState(state)).toBe("running");
  }
  expect(cloudSessionRouteState("exited")).toBe("exited");
  // a failed turn or limit wedge parks the session: not routable, but not an unknown state.
  expect(cloudSessionRouteState("errored")).toBe("exited");
  expect(cloudSessionRouteState("limit_wedged")).toBe("exited");
  expect(() => cloudSessionRouteState("unknown")).toThrow("invalid session route state");
});

test("encrypted command binds every clear routing field", () => {
  const envelope = encryptCloudCommand({
    networkID: "network-1",
    epoch: 4,
    contentKey,
    issuedAtMs: 1_800_000_000_000,
    lifetimeMs: 15 * 60 * 1000,
    commandID: "command-1",
    requestingDeviceID: "device-1",
    machineID: "machine-1",
    sessionID: "session-1",
    kind: "send",
    payload: { text: "edge must not read this", options: ["one", "two"] },
    randomBytes,
  });
  expect(JSON.stringify(envelope)).not.toContain("edge must not read this");
  expect(decryptCloudCommand({ envelope, contentKey })).toEqual({
    text: "edge must not read this",
    options: ["one", "two"],
  });

  expect(() =>
    decryptCloudCommand({
      envelope: { ...envelope, session_id: "session-2" },
      contentKey,
    }),
  ).toThrow();
  expect(() =>
    decryptCloudCommand({
      envelope: { ...envelope, kind: "answer" },
      contentKey,
    }),
  ).toThrow();
  expect(() =>
    decryptCloudCommand({
      envelope: { ...envelope, requesting_device_id: "device-2" },
      contentKey,
    }),
  ).toThrow();
  expect(() =>
    decryptCloudCommand({
      envelope: { ...envelope, issued_at_ms: envelope.issued_at_ms + 1 },
      contentKey,
    }),
  ).toThrow();
  expect(() =>
    decryptCloudCommand({
      envelope: { ...envelope, expires_at_ms: envelope.expires_at_ms + 1 },
      contentKey,
    }),
  ).toThrow();
});

test("encrypted command rejects ciphertext modification", () => {
  const envelope = encryptCloudCommand({
    networkID: "network-1",
    epoch: 4,
    contentKey,
    issuedAtMs: 1_800_000_000_000,
    lifetimeMs: 15 * 60 * 1000,
    commandID: "command-1",
    requestingDeviceID: "device-1",
    machineID: "machine-1",
    sessionID: null,
    kind: "spawn",
    payload: { prompt: "private prompt" },
    randomBytes,
  });
  const ciphertext = decodeBase64URL(envelope.ciphertext);
  ciphertext[ciphertext.length - 1] ^= 1;
  expect(() =>
    decryptCloudCommand({
      envelope: { ...envelope, ciphertext: encodeBase64URL(ciphertext) },
      contentKey,
    }),
  ).toThrow();
});

test("encrypted command result binds command, machine, and recipient device", () => {
  const result = encryptCloudCommandResult({
    networkID: "network-1",
    epoch: 4,
    contentKey,
    commandID: "command-1",
    machineID: "machine-1",
    recipientDeviceID: "device-1",
    payload: { grant: "opaque-machine-capability" },
    randomBytes,
  });
  expect(JSON.stringify(result)).not.toContain("opaque-machine-capability");
  expect(decryptCloudCommandResult({ envelope: result, contentKey })).toEqual({
    grant: "opaque-machine-capability",
  });
  for (const envelope of [
    { ...result, network_id: "network-2" },
    { ...result, epoch: 5 },
    { ...result, command_id: "command-2" },
    { ...result, machine_id: "machine-2" },
    { ...result, recipient_device_id: "device-2" },
  ]) {
    expect(() => decryptCloudCommandResult({ envelope, contentKey })).toThrow();
  }
  expect(
    parseCloudCommandAcknowledgement({
      version: 1,
      command_id: "command-1",
      status: "applied",
      result,
    }),
  ).toEqual({ version: 1, command_id: "command-1", status: "applied", result });
  expect(() =>
    parseCloudCommandAcknowledgement({
      version: 1,
      command_id: "command-1",
      status: "failed",
      error: "owner rejected command",
      result,
    }),
  ).toThrow("invalid command acknowledgement");
});

test("control projections reject content-bearing fields", () => {
  expect(() =>
    parseCloudMachineLease({
      version: 1,
      machine_id: "machine-1",
      tunnel_origin: "https://machine.example.com",
      tailscale_origins: [],
      encryption_key_fingerprint: encodeBase64URL(new Uint8Array(32)),
      cwd: "/private/project",
    }),
  ).toThrow("forbidden fields");
  expect(() =>
    parseCloudSessionRoute({
      version: 1,
      session_id: "session-1",
      machine_id: "machine-1",
      state: "running",
      title: "private title",
    }),
  ).toThrow("forbidden fields");
  expect(() =>
    parseCloudCommandEnvelope({
      version: 1,
      suite: "XChaCha20-Poly1305-HKDF-SHA256",
      network_id: "network-1",
      epoch: 1,
      command_id: "command-1",
      machine_id: "machine-1",
      session_id: null,
      kind: "send",
      nonce: encodeBase64URL(new Uint8Array(24)),
      ciphertext: encodeBase64URL(new Uint8Array(16)),
      text: "plaintext must not cross the control wire",
    }),
  ).toThrow("forbidden fields");
});


test("encrypted spawn carries eight full-sized files while other commands keep their limit", () => {
  const payload = {
    cwd: "/peer/repo",
    command: ["/bin/bash"],
    prompt_override: "Read ~/briefs/0.md",
    carried_files: Array.from({ length: 8 }, (_, index) => ({
      relative_path: `briefs/${index}.md`,
      content_base64: Buffer.alloc(256 * 1024, index).toString("base64"),
    })),
  };
  const options = {
    networkID: NETWORK_ID,
    epoch: 4,
    contentKey,
    issuedAtMs: 1_800_000_000_000,
    lifetimeMs: 60_000,
    commandID: "large-spawn",
    requestingDeviceID: "device-1",
    machineID: "machine-1",
    sessionID: null,
    payload,
    randomBytes,
  };
  const envelope = encryptCloudCommand({ ...options, kind: "spawn" });
  expect(decryptCloudCommand({ envelope, contentKey })).toEqual(payload);
  expect(() => encryptCloudCommand({ ...options, kind: "send" })).toThrow("payload is too large");
  expect(() => parseCloudCommandEnvelope({ ...envelope, kind: "send" })).toThrow();
});

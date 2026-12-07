import { x25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import { attachmentMultipart } from "./attachmentMultipart";
import {
  CAPABILITY_REPLAY_RETENTION_MS,
  CapabilityReplayGuard,
  createCapabilityProof,
  type CapabilityGrantV1,
  type CapabilityReplayStore,
} from "./capabilityGrant";
import {
  CAPABILITY_GRANT_HEADER,
  CAPABILITY_PROOF_HEADER,
  CapabilityAuthorizer,
  CAPABILITY_GRANT_LEDGER_RETENTION_MS,
  CapabilityGrantMemo,
  encodeCapabilityHeaders,
  type CapabilityGrantLedger,
} from "./capabilityMiddleware";
import { pinnedMachineKeyBytes, verifyPinnedMachineKey } from "./capabilityRoute";

const grantSecret = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 11 + 5) & 0xff);
const machinePublicKey = x25519.getPublicKey(machinePrivateKey);
const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 7 + 3) & 0xff);
const devicePublicKey = x25519.getPublicKey(devicePrivateKey);
const deviceFingerprint = encodeBase64URL(sha256(devicePublicKey));

const NOW = 1_800_000_000_000;

function countingRandomBytes() {
  let counter = 0;
  return (length: number) => {
    counter += 1;
    return Uint8Array.from({ length }, (_, index) => (index * 31 + counter * 97) & 0xff);
  };
}

function machineRoute(publicKey: Uint8Array) {
  return {
    version: 1 as const,
    session_id: "session-1",
    machine_id: "machine-1",
    state: "running" as const,
    tunnel_origin: "https://machine-1.example.com",
    tailscale_origins: [],
    machine_public_key: encodeBase64URL(publicKey),
    encryption_key_fingerprint: encodeBase64URL(sha256(publicKey)),
    online: true,
    lease_expires_at_ms: NOW + 600_000,
  };
}

const machinePin = {
  version: 1 as const,
  machine_id: "machine-1",
  public_key: encodeBase64URL(machinePublicKey),
  key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
};

const pinnedMachine = verifyPinnedMachineKey({
  route: machineRoute(machinePublicKey),
  pinned: machinePin,
});

function authorizer(overrides: Partial<Parameters<typeof makeConfig>[0]> = {}) {
  return new CapabilityAuthorizer(makeConfig(overrides));
}

function makeConfig(overrides: {
  readonly enrolled?: boolean;
  readonly now?: () => number;
  readonly replayStore?: CapabilityReplayStore;
  readonly grantLedger?: CapabilityGrantLedger;
} = {}) {
  return {
    machineID: "machine-1",
    networkID: "network-1",
    epoch: 4,
    grantSecret,
    machinePrivateKey,
    lookupDevice: (fingerprint: string) =>
      overrides.enrolled === false || fingerprint !== deviceFingerprint
        ? undefined
        : devicePublicKey,
    now: overrides.now ?? (() => NOW),
    randomBytes: countingRandomBytes(),
    replayStore: overrides.replayStore ?? new CapabilityReplayGuard(),
    grantLedger: overrides.grantLedger ?? new CapabilityGrantMemo(),
  };
}

function headersFor(grant: CapabilityGrantV1, path: string, body = new Uint8Array()) {
  const proof = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path,
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });
  const encoded = encodeCapabilityHeaders(grant, proof);
  return {
    get: (name: string) => encoded[name] ?? null,
  };
}

function proofForEncodedCap(grant: CapabilityGrantV1) {
  return createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/terminal",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });
}

function mint(auth: CapabilityAuthorizer, grantID = "grant-1", commandID = "command-1") {
  return auth.mint({
    commandID,
    grantID,
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: "session-1",
    scope: { methods: ["GET", "WS"], path_prefix: "/session/session-1" },
    lifetimeMs: 60_000,
  });
}

test("a minted grant authorizes the request it was scoped for", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const result = auth.authorize({
    headers: headersFor(grant, path),
    method: "GET",
    path,
    body: new Uint8Array(),
  });
  expect(result.sessionID).toBe("session-1");
  expect(result.deviceKeyFingerprint).toBe(deviceFingerprint);
});

test("an attachment upload's multipart content type survives proof binding", () => {
  const auth = authorizer();
  const grant = auth.mint({
    commandID: "command-upload",
    grantID: "grant-upload",
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: null,
    scope: { methods: ["POST"], path_prefix: "/api/attachments" },
    lifetimeMs: 60_000,
  });
  const upload = attachmentMultipart({
    sessionID: "m18248",
    name: "probe.txt",
    mimeType: "text/plain",
    bytes: new TextEncoder().encode("probe"),
    randomBytes: countingRandomBytes(),
  });
  const proof = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path: "/api/attachments",
    contentType: upload.contentType,
    body: upload.body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });
  const encoded = encodeCapabilityHeaders(grant, proof);
  const result = auth.authorize({
    headers: { get: (name: string) => encoded[name] ?? null },
    method: "POST",
    path: "/api/attachments",
    contentType: upload.contentType,
    body: upload.body,
  });
  expect(result.deviceKeyFingerprint).toBe(deviceFingerprint);

  // the conventional "; boundary=" spelling is not a visible-ASCII value, so
  // a proof cannot carry it.
  expect(() =>
    createCapabilityProof({
      grant,
      devicePrivateKey,
      machineKey: pinnedMachine,
      method: "POST",
      path: "/api/attachments",
      contentType: upload.contentType.replace(";", "; "),
      body: upload.body,
      issuedAtMs: NOW,
      randomBytes: countingRandomBytes(),
    }),
  ).toThrow(/invalid request content type/);
});

test("a device that is not enrolled can neither be minted for nor authorize", () => {
  const auth = authorizer({ enrolled: false });
  expect(() => mint(auth)).toThrow(/not enrolled/);

  // and a grant minted while enrolled stops working once the device is gone,
  // which is what revocation has to mean for the direct plane.
  const grant = mint(authorizer());
  const path = "/session/session-1/terminal";
  expect(() =>
    auth.authorize({ headers: headersFor(grant, path), method: "GET", path, body: new Uint8Array() }),
  ).toThrow(/not enrolled/);
});

test("authorization is bound to the exact request, not just the grant", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const headers = headersFor(grant, path);

  // same valid headers replayed against a different path or body must fail.
  expect(() =>
    auth.authorize({ headers, method: "GET", path: "/session/session-1/diff", body: new Uint8Array() }),
  ).toThrow();
  expect(() =>
    auth.authorize({ headers, method: "GET", path, body: new TextEncoder().encode("swapped") }),
  ).toThrow();
});

test("one authorizer shares a replay guard across every request", () => {
  // the reason the guard lives on the authorizer: a per-request guard would
  // remember nothing and make the replay check theatre.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const headers = headersFor(grant, path);
  const request = { headers, method: "GET" as const, path, body: new Uint8Array() };

  expect(() => auth.authorize(request)).not.toThrow();
  expect(() => auth.authorize(request)).toThrow(/already used/);
});

test("missing, malformed, or oversized capability headers are refused", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const good = headersFor(grant, path);
  const request = (headers: { get(name: string): string | null }) => ({
    headers,
    method: "GET" as const,
    path,
    body: new Uint8Array(),
  });

  expect(() => auth.authorize(request({ get: () => null }))).toThrow(/missing capability headers/);
  expect(() =>
    auth.authorize(
      request({
        get: (name) => (name === CAPABILITY_PROOF_HEADER ? null : good.get(name)),
      }),
    ),
  ).toThrow(/missing capability headers/);
  expect(() =>
    auth.authorize(
      request({
        get: (name) => (name === CAPABILITY_GRANT_HEADER ? "not base64url!!" : good.get(name)),
      }),
    ),
  ).toThrow();
  expect(() =>
    auth.authorize(
      request({
        get: (name) => (name === CAPABILITY_GRANT_HEADER ? "A".repeat(9000) : good.get(name)),
      }),
    ),
  ).toThrow(/too large/);
});

test("the encoder enforces the encoded grant and proof caps", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const proof = proofForEncodedCap(grant);
  const oversizedGrant = { ...grant, grant_id: "g".repeat(3_200) } as CapabilityGrantV1;
  expect(new TextEncoder().encode(JSON.stringify(oversizedGrant)).byteLength).toBeLessThan(4_096);
  expect(() => encodeCapabilityHeaders(oversizedGrant, proof)).toThrow(/grant header is too large/);

  const oversizedProof = { ...proof, padding: "p".repeat(1_300) } as typeof proof;
  expect(new TextEncoder().encode(JSON.stringify(oversizedProof)).byteLength).toBeLessThan(2_048);
  expect(() => encodeCapabilityHeaders(grant, oversizedProof)).toThrow(/proof header is too large/);
});

test("an expired grant stops authorizing once the machine clock moves past it", () => {
  const grant = mint(authorizer());
  const late = authorizer({ now: () => NOW + 61_000 });
  const path = "/session/session-1/terminal";
  expect(() =>
    late.authorize({ headers: headersFor(grant, path), method: "GET", path, body: new Uint8Array() }),
  ).toThrow(/expired/);
});

// ---------------------------------------------------------------------------
// the pinned machine key: the anchor that makes the DH meaningful
// ---------------------------------------------------------------------------

test("a route carrying a substituted machine key is refused", () => {
  // the MITM this exists to stop: a hostile edge swaps in a valid keypair of
  // its own, consistent with itself, so no curve check can catch it. Only the
  // pairing pin can.
  const attackerPrivate = Uint8Array.from({ length: 32 }, (_, index) => (index * 3 + 1) & 0xff);
  const attackerPublic = x25519.getPublicKey(attackerPrivate);
  const substituted = machineRoute(attackerPublic);
  // note the route is internally consistent: its fingerprint matches its key.
  expect(substituted.encryption_key_fingerprint).toBe(encodeBase64URL(sha256(attackerPublic)));

  expect(() => verifyPinnedMachineKey({ route: substituted, pinned: machinePin })).toThrow(
    /does not match trusted pairing/,
  );
});

test("a pinned key resolves to the pinned bytes, never the route's copy", () => {
  const pinned = verifyPinnedMachineKey({ route: machineRoute(machinePublicKey), pinned: machinePin });
  expect(encodeBase64URL(pinnedMachineKeyBytes(pinned))).toBe(encodeBase64URL(machinePublicKey));
  expect(pinned.machineID).toBe("machine-1");
  // copied out, so a caller cannot mutate the registered key.
  pinnedMachineKeyBytes(pinned).fill(0);
  expect(encodeBase64URL(pinnedMachineKeyBytes(pinned))).toBe(encodeBase64URL(machinePublicKey));
});

test("a malformed or mismatched pin is refused", () => {
  const route = machineRoute(machinePublicKey);
  expect(() => verifyPinnedMachineKey({ route, pinned: null })).toThrow();
  expect(() => verifyPinnedMachineKey({ route, pinned: { ...machinePin, extra: 1 } })).toThrow();
  // a pin whose fingerprint does not match its own key is self-inconsistent.
  expect(() =>
    verifyPinnedMachineKey({
      route,
      pinned: { ...machinePin, key_fingerprint: encodeBase64URL(sha256(devicePublicKey)) },
    }),
  ).toThrow();
  // right key, wrong machine.
  expect(() =>
    verifyPinnedMachineKey({ route, pinned: { ...machinePin, machine_id: "machine-2" } }),
  ).toThrow();
});

test("a forged pinned-key handle cannot reach the DH", () => {
  // the runtime must enforce the boundary that TypeScript private cannot.
  const attackerPrivate = Uint8Array.from({ length: 32 }, (_, index) => (index * 3 + 1) & 0xff);
  const attackerPublic = x25519.getPublicKey(attackerPrivate);
  const real = verifyPinnedMachineKey({ route: machineRoute(machinePublicKey), pinned: machinePin });

  const forgeries = [
    // a plain object shaped like the handle
    { machineID: "machine-1" },
    // a copy of a genuine handle: same own properties, not the same identity
    { ...real },
    Object.assign(Object.create(Object.getPrototypeOf(real)), { machineID: "machine-1" }),
    // carrying attacker bytes in an own property, which is what the old
    // field-based design exposed
    { machineID: "machine-1", key: attackerPublic },
  ];
  for (const forged of forgeries) {
    expect(() => pinnedMachineKeyBytes(forged as never)).toThrow(/pinned pairing verification/);
    expect(() =>
      createCapabilityProof({
        grant: mint(authorizer()),
        devicePrivateKey,
        machineKey: forged as never,
        method: "GET",
        path: "/session/session-1/terminal",
        body: new Uint8Array(),
        issuedAtMs: NOW,
        randomBytes: countingRandomBytes(),
      }),
    ).toThrow(/pinned pairing verification/);
  }

  // a genuine handle is frozen, so writing attacker bytes onto it throws in
  // module strict mode rather than quietly taking effect, and the registered
  // key is unreachable from the object either way.
  expect(() => {
    (real as unknown as { key?: Uint8Array }).key = attackerPublic;
  }).toThrow(TypeError);
  expect(Object.values(real as object)).not.toContain(machinePublicKey);
  expect(encodeBase64URL(pinnedMachineKeyBytes(real))).toBe(encodeBase64URL(machinePublicKey));
});

test("replay protection spans authorizers that share the guard, and only those", () => {
  // a second authorizer for the same machine with its own guard would accept a
  // proof the first already spent. The guard is injected so that is a visible
  // choice rather than the default.
  const replayStore = new CapabilityReplayGuard();
  const first = authorizer({ replayStore });
  const second = authorizer({ replayStore });
  const grant = mint(first);
  const path = "/session/session-1/terminal";
  const request = {
    headers: headersFor(grant, path),
    method: "GET" as const,
    path,
    body: new Uint8Array(),
  };

  expect(() => first.authorize(request)).not.toThrow();
  // the point: a different instance, sharing state, still refuses the replay.
  expect(() => second.authorize(request)).toThrow(/already used/);
});

test("authorize returns the verified bytes, which mutating the caller's buffer cannot change", () => {
  // the handler must act on what was signed. Hashing a caller-held mutable
  // buffer and letting the handler re-read it leaves a window where the bytes
  // the handler sees are not the bytes that were authorized.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const body = new TextEncoder().encode("authentic payload");
  const result = auth.authorize({
    headers: headersFor(grant, path, body),
    method: "GET",
    path,
    body,
  });

  expect(new TextDecoder().decode(result.body)).toBe("authentic payload");
  body.fill(0);
  expect(new TextDecoder().decode(result.body)).toBe("authentic payload");
});

test("a custom replay store works through the seam and survives a restart", () => {
  // what the machine integration actually needs: replay state behind an
  // interface it can back with durable storage. This stands in for that, with
  // a backing map that outlives the authorizer the way a disk-backed store
  // outlives a process.
  const persisted = new Map<string, number>();
  const durableStore = {
    consume(entry: {
      grantMac: string;
      nonce: string;
      issuedAtMs: number;
      nowMs: number;
      replayUntilMs: number;
    }) {
      const key = `${entry.grantMac}:${entry.nonce}`;
      if (persisted.has(key)) throw new Error("capability proof nonce was already used");
      persisted.set(key, entry.replayUntilMs);
    },
    prune(nowMs: number) {
      for (const [key, replayUntilMs] of persisted) {
        if (replayUntilMs <= nowMs) persisted.delete(key);
      }
    },
  };

  const before = authorizer({ replayStore: durableStore });
  const grant = mint(before);
  const path = "/session/session-1/terminal";
  const request = {
    headers: headersFor(grant, path),
    method: "GET" as const,
    path,
    body: new Uint8Array(),
  };
  expect(() => before.authorize(request)).not.toThrow();

  // the sidecar restarts: a brand new authorizer, same durable store.
  const after = authorizer({ replayStore: durableStore });
  expect(() => after.authorize(request)).toThrow(/already used/);

  // and the store is what expires entries, not the authorizer.
  durableStore.prune(NOW + CAPABILITY_REPLAY_RETENTION_MS + 1);
  expect(persisted.size).toBe(0);
});

test("minting is idempotent per cloud command, even across a restart", () => {
  // the exact daemon failure: apply command -> ledger write throws -> command
  // retries. Minting again would produce a second, independently valid grant,
  // because each mint draws fresh randomness and grant identity is the MAC.
  const grantLedger = new CapabilityGrantMemo();
  const auth = authorizer({ grantLedger });

  const first = mint(auth, "grant-1", "command-1");
  const retry = mint(auth, "grant-1", "command-1");
  expect(retry.mac).toBe(first.mac);
  expect(retry.nonce).toBe(first.nonce);

  // and after a restart, with the ledger durable, the retry still matches.
  const afterRestart = authorizer({ grantLedger });
  expect(mint(afterRestart, "grant-1", "command-1").mac).toBe(first.mac);

  // a genuinely different command still gets its own grant.
  const other = mint(auth, "grant-1", "command-2");
  expect(other.mac).not.toBe(first.mac);
});

test("reusing a command id for different terms is refused, not silently reused", () => {
  // returning the first grant for a changed request would quietly ignore the
  // new scope, which is worse than failing.
  const auth = authorizer();
  mint(auth, "grant-1", "command-1");

  expect(() =>
    auth.mint({
      commandID: "command-1",
      grantID: "grant-1",
      deviceKeyFingerprint: deviceFingerprint,
      sessionID: "session-1",
      scope: { methods: ["GET", "POST", "WS"], path_prefix: "/" },
      lifetimeMs: 60_000,
    }),
  ).toThrow(/reused for a different capability request/);

  expect(() =>
    auth.mint({
      commandID: "command-1",
      grantID: "grant-2",
      deviceKeyFingerprint: deviceFingerprint,
      sessionID: "session-1",
      scope: { methods: ["GET", "WS"], path_prefix: "/session/session-1" },
      lifetimeMs: 60_000,
    }),
  ).toThrow(/reused for a different capability request/);
});

test("a mint that loses the race returns the winner's grant, not its own", () => {
  // models the real race: two mints for one command both read an empty ledger,
  // both mint, and one write lands first. mint must return what the ledger
  // kept, or two independently valid grants escape for one command.
  const auth = authorizer();
  const winner = mint(auth, "grant-1", "command-winner");

  let reads = 0;
  const racingLedger: CapabilityGrantLedger = {
    // the loser's read happens before the winner's write is visible.
    get: () => {
      reads += 1;
      return undefined;
    },
    // by the time it writes, the winner is already recorded.
    putIfAbsent: () => winner,
  };
  const loser = authorizer({ grantLedger: racingLedger });
  const result = loser.mint({
    commandID: "command-winner",
    grantID: "grant-1",
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: "session-1",
    scope: { methods: ["GET", "WS"], path_prefix: "/session/session-1" },
    lifetimeMs: 60_000,
  });
  expect(reads).toBe(1);
  expect(result.mac).toBe(winner.mac);
});

test("the ledger alone carries idempotence, even if the read path is skipped", () => {
  // putIfAbsent is the guarantee; get is a fast path that also enables the
  // changed-terms check. Prove idempotence holds through putIfAbsent by
  // driving a ledger whose reads always miss.
  const memo = new CapabilityGrantMemo();
  const readThroughLedger: CapabilityGrantLedger = {
    get: () => undefined,
    putIfAbsent: (commandID, grant) => memo.putIfAbsent(commandID, grant),
  };
  const auth = authorizer({ grantLedger: readThroughLedger });
  const first = mint(auth, "grant-1", "command-1");
  const retry = mint(auth, "grant-1", "command-1");
  expect(retry.mac).toBe(first.mac);
});

test("an invalid command id is refused before anything is minted", () => {
  const auth = authorizer();
  for (const commandID of ["", "has spaces", "a".repeat(257)]) {
    expect(() => mint(auth, "grant-1", commandID)).toThrow(/invalid cloud command id/);
  }
});

test("a combined store must expire replay and grant state on different clocks", () => {
  // one object may implement both interfaces, and then it has a single prune.
  // The two retentions differ by an order of magnitude, so pruning grant
  // records on the replay window would drop them at about 60s and let a command
  // retried minutes later mint a second live grant.
  expect(CAPABILITY_GRANT_LEDGER_RETENTION_MS).toBeGreaterThan(CAPABILITY_REPLAY_RETENTION_MS);

  const memo = new CapabilityGrantMemo();
  const combined = {
    ...new CapabilityReplayGuard(),
    consume(entry: {
      grantMac: string;
      nonce: string;
      issuedAtMs: number;
      nowMs: number;
      replayUntilMs: number;
    }) {
      void entry;
    },
    prune(nowMs: number) {
      // correct: grant records use their own, longer window.
      memo.prune(nowMs);
    },
    get: (commandID: string) => memo.get(commandID),
    putIfAbsent: (commandID: string, grant: CapabilityGrantV1) => memo.putIfAbsent(commandID, grant),
  };

  const auth = authorizer({ replayStore: combined, grantLedger: combined });
  // a long-lived grant is the case that matters: a 60s grant expires before the
  // replay window anyway, so it cannot show the divergence.
  const request = {
    commandID: "command-1",
    grantID: "grant-1",
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: "session-1" as string | null,
    scope: { methods: ["GET", "WS"] as const, path_prefix: "/session/session-1" },
    lifetimeMs: CAPABILITY_GRANT_LEDGER_RETENTION_MS,
  };
  const first = auth.mint(request);

  // a prune at the replay window must NOT drop the grant record: the command
  // is still retryable for the rest of the grant's life.
  combined.prune(NOW + CAPABILITY_REPLAY_RETENTION_MS + 1);
  expect(auth.mint(request).mac).toBe(first.mac);

  // once the grant itself has expired the record is dead weight and may go.
  combined.prune(first.expires_at_ms + 1);
  expect(memo.size).toBe(0);
});

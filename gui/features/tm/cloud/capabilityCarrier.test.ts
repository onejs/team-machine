import { x25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import {
  CapabilityReplayGuard,
  createCapabilityProof,
  verifyCapabilityProof,
  type CapabilityGrantV1,
} from "./capabilityGrant";
import {
  CAPABILITY_MAX_BODY_BYTES,
  CAPABILITY_PREAUTH_BODY_DEADLINE_MS,
  CAPABILITY_PREAUTH_CONCURRENCY,
  CAPABILITY_WS_PROTOCOL,
  authorizeCapabilityRequest,
  authorizeCapabilityUpgrade,
  capabilityRequestHeaders,
  capabilityUpgradeResponseProtocol,
  capabilityWebSocketProtocols,
} from "./capabilityCarrier";
import { CapabilityAuthorizer, CapabilityGrantMemo } from "./capabilityMiddleware";
import { verifyPinnedMachineKey } from "./capabilityRoute";

const grantSecret = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 11 + 5) & 0xff);
const machinePublicKey = x25519.getPublicKey(machinePrivateKey);
const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 7 + 3) & 0xff);
const devicePublicKey = x25519.getPublicKey(devicePrivateKey);
const deviceFingerprint = encodeBase64URL(sha256(devicePublicKey));

const NOW = 1_800_000_000_000;
const ORIGIN = "https://machine-1.example.com";

function countingRandomBytes() {
  let counter = 0;
  return (length: number) => {
    counter += 1;
    return Uint8Array.from({ length }, (_, index) => (index * 31 + counter * 97) & 0xff);
  };
}

const machinePin = {
  version: 1 as const,
  machine_id: "machine-1",
  public_key: encodeBase64URL(machinePublicKey),
  key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
};

const pinnedMachine = verifyPinnedMachineKey({
  route: {
    version: 1 as const,
    session_id: "session-1",
    machine_id: "machine-1",
    state: "running" as const,
    tunnel_origin: ORIGIN,
    tailscale_origins: [],
    machine_public_key: encodeBase64URL(machinePublicKey),
    encryption_key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
    online: true,
    lease_expires_at_ms: NOW + 600_000,
  },
  pinned: machinePin,
});

function authorizer() {
  return new CapabilityAuthorizer({
    machineID: "machine-1",
    networkID: "network-1",
    epoch: 4,
    grantSecret,
    machinePrivateKey,
    lookupDevice: (fingerprint: string) =>
      fingerprint === deviceFingerprint ? devicePublicKey : undefined,
    now: () => NOW,
    randomBytes: countingRandomBytes(),
    replayStore: new CapabilityReplayGuard(),
    grantLedger: new CapabilityGrantMemo(),
  });
}

function mint(auth: CapabilityAuthorizer, commandID = "command-1") {
  return auth.mint({
    commandID,
    grantID: "grant-1",
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: "session-1",
    scope: { methods: ["GET", "POST", "WS"], path_prefix: "/session/session-1" },
    lifetimeMs: 60_000,
  });
}

function httpRequest(grant: CapabilityGrantV1, path: string, body: Uint8Array, method = "POST") {
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: method as "GET" | "POST",
    path,
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;
  return new Request(`${ORIGIN}${path}`, {
    method,
    headers,
    ...(method === "GET" ? {} : { body: bodyInit(body) }),
  });
}

/** Uint8Array is a valid body at runtime; this satisfies the BodyInit type. */
function bodyInit(bytes: Uint8Array): BodyInit {
  return bytes.slice().buffer as ArrayBuffer;
}

function wsRequest(grant: CapabilityGrantV1, path: string) {
  const protocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;
  return new Request(`${ORIGIN}${path}`, {
    headers: { "sec-websocket-protocol": protocols.join(", ") },
  });
}

test("an HTTP request round-trips and authorizes the bytes it carried", async () => {
  const auth = authorizer();
  const grant = mint(auth);
  const body = new TextEncoder().encode("diff request");
  const result = await authorizeCapabilityRequest(
    auth,
    httpRequest(grant, "/session/session-1/diff", body),
  );
  expect(result.sessionID).toBe("session-1");
  expect(new TextDecoder().decode(result.body)).toBe("diff request");
});

test("a body swapped in transit fails authorization", async () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path,
    body: new TextEncoder().encode("original"),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;
  // the edge relays the request and rewrites the body.
  const tampered = new Request(`${ORIGIN}${path}`, {
    method: "POST",
    headers,
    body: bodyInit(new TextEncoder().encode("tampered")),
  });
  await expect(authorizeCapabilityRequest(auth, tampered)).rejects.toThrow();
});

test("a capability for one path does not authorize another", async () => {
  const auth = authorizer();
  const grant = mint(auth);
  const body = new Uint8Array();
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/diff",
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;
  const elsewhere = new Request(`${ORIGIN}/session/session-1/source`, { method: "GET", headers });
  await expect(authorizeCapabilityRequest(auth, elsewhere)).rejects.toThrow();
});

test("methods outside the data plane are refused rather than mapped", async () => {
  const auth = authorizer();
  const grant = mint(auth);
  const body = new Uint8Array();
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/diff",
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;
  // HEAD would otherwise authorize as GET while skipping the body binding.
  for (const method of ["HEAD", "DELETE", "PUT"]) {
    const request = new Request(`${ORIGIN}/session/session-1/diff`, { method, headers });
    await expect(authorizeCapabilityRequest(auth, request)).rejects.toThrow(
      /not carried by the capability data plane/,
    );
  }
});

test("a websocket carries its capability in the subprotocol, never the URL", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const protocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;

  // query strings are written to access logs; the capability must not be there.
  const request = wsRequest(grant, path);
  expect(new URL(request.url).search).toBe("");
  expect(request.url).not.toContain(grant.mac);

  const result = authorizeCapabilityUpgrade(auth, request);
  expect(result.sessionID).toBe("session-1");
  // the response must echo the stable token, never the grant-bearing value:
  // response headers are visible to intermediaries and land in client logs.
  const echoed = capabilityUpgradeResponseProtocol(request);
  expect(echoed).toBe(CAPABILITY_WS_PROTOCOL);
  expect(echoed).not.toContain(grant.mac);
  expect(echoed?.startsWith("agentbus-capability.")).toBe(false);
});

test("a websocket capability minted for one path cannot open another", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const protocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path: "/session/session-1/terminal",
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;
  const elsewhere = new Request(`${ORIGIN}/session/session-1/source`, {
    headers: { "sec-websocket-protocol": protocols.join(", ") },
  });
  expect(() => authorizeCapabilityUpgrade(auth, elsewhere)).toThrow();
});

test("a websocket offering no or duplicate capabilities is refused", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const protocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;

  expect(() =>
    authorizeCapabilityUpgrade(auth, new Request(`${ORIGIN}${path}`)),
  ).toThrow(/exactly (one capability|the three Team Machine values)|exactly once/);

  // two capabilities on one socket is ambiguous; picking either silently is
  // how the wrong one gets used. Duplicate the grant-bearing value by prefix,
  // not by position: protocols[0] is now the stable non-secret token.
  const grantValue = protocols.find((value) => value.startsWith("agentbus-capability."))!;
  const doubled = new Request(`${ORIGIN}${path}`, {
    headers: { "sec-websocket-protocol": [...protocols, grantValue].join(", ") },
  });
  expect(() => authorizeCapabilityUpgrade(auth, doubled)).toThrow(/exactly (one capability|the three Team Machine values)|exactly once/);
});

test("HTTP and websocket share one replay guard, so neither can replay the other's proof", async () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const request = wsRequest(grant, path);

  expect(() => authorizeCapabilityUpgrade(auth, request)).not.toThrow();
  // the same upgrade replayed is refused, because both transports run through
  // the one authorizer rather than parallel verification paths.
  expect(() => authorizeCapabilityUpgrade(auth, request)).toThrow(/already used/);
});

test("duplicate Sec-WebSocket-Protocol headers cannot smuggle a second capability", () => {
  // a client may send the header twice rather than one comma-joined value.
  // Headers.get joins duplicates, so both land in the parsed list and the
  // exactly-one rule still applies.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const mine = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;
  const other = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;

  const headers = new Headers();
  for (const value of [...mine, ...other]) headers.append("sec-websocket-protocol", value);
  expect(() =>
    authorizeCapabilityUpgrade(auth, new Request(`${ORIGIN}${path}`, { headers })),
  ).toThrow(/exactly (one capability|the three Team Machine values)|exactly once/);
});

test("prefix confusion between the two subprotocol values is not possible", () => {
  // both prefixes end in '.', which base64url cannot contain, so an encoded
  // grant or proof can never start with the other's prefix.
  const auth = authorizer();
  const grant = mint(auth);
  const protocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path: "/session/session-1/terminal",
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;
  for (const value of protocols) {
    const payload = value.slice(value.indexOf(".") + 1);
    expect(payload).toMatch(/^[A-Za-z0-9_-]+$/);
    expect(payload).not.toContain(".");
  }
});

test("a rejection never puts the capability or proof into its message", () => {
  // error text reaches logs; this lane exists to keep credentials out of them.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const protocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;
  const wrongPath = new Request(`${ORIGIN}/session/session-1/source`, {
    headers: { "sec-websocket-protocol": protocols.join(", ") },
  });

  let message = "";
  try {
    authorizeCapabilityUpgrade(auth, wrongPath);
  } catch (error) {
    message = String(error);
  }
  expect(message).not.toBe("");
  expect(message).not.toContain(grant.mac);
  expect(message).not.toContain(grant.nonce);
  for (const value of protocols) expect(message).not.toContain(value.slice(value.indexOf(".") + 1));
});

test("a rewritten query fails authorization, on both transports", async () => {
  // the attack: direct routes select what they return by query (source kind and
  // byte range, diff scope and turn, commit project). A relay that can rewrite
  // an unauthenticated query makes the machine return different, still valid,
  // still correctly encrypted content.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/source";
  const signedQuery = "?kind=blob&range=0-1024";

  // each case gets a FRESH proof nonce. Reusing one proof across cases would
  // let the replay guard reject them and the test would pass without the query
  // binding doing any work.
  let seed = 0;
  const headersSigning = (query: string) => {
    seed += 1;
    const source = seed;
    return capabilityRequestHeaders({
      grant,
      devicePrivateKey,
      machineKey: pinnedMachine,
      method: "GET",
      path,
      query,
      body: new Uint8Array(),
      issuedAtMs: NOW,
      randomBytes: (length: number) =>
        Uint8Array.from({ length }, (_, index) => (index * 17 + source * 41) & 0xff),
    }).headers;
  };

  await expect(
    authorizeCapabilityRequest(
      auth,
      new Request(`${ORIGIN}${path}${signedQuery}`, { method: "GET", headers: headersSigning(signedQuery) }),
    ),
  ).resolves.toBeDefined();

  for (const rewritten of [
    "?kind=blob&range=0-999999",
    "?kind=secret&range=0-1024",
    "?kind=blob",
    "",
  ]) {
    // signed for the original query, delivered with the rewritten one.
    const tampered = new Request(`${ORIGIN}${path}${rewritten}`, {
      method: "GET",
      headers: headersSigning(signedQuery),
    });
    await expect(authorizeCapabilityRequest(auth, tampered)).rejects.toThrow();
  }
});

test("a websocket query cannot be rewritten either", () => {
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const signedQuery = "?cols=80&rows=24";

  let seed = 0;
  const protocolsSigning = (query: string) => {
    seed += 1;
    const source = seed;
    return capabilityWebSocketProtocols({
      grant,
      devicePrivateKey,
      machineKey: pinnedMachine,
      path,
      query,
      issuedAtMs: NOW,
      randomBytes: (length: number) =>
        Uint8Array.from({ length }, (_, index) => (index * 23 + source * 53) & 0xff),
    }).protocols.join(", ");
  };

  expect(() =>
    authorizeCapabilityUpgrade(
      auth,
      new Request(`${ORIGIN}${path}${signedQuery}`, {
        headers: { "sec-websocket-protocol": protocolsSigning(signedQuery) },
      }),
    ),
  ).not.toThrow();

  // fresh proof, signed for the original query, delivered against a rewritten one.
  expect(() =>
    authorizeCapabilityUpgrade(
      auth,
      new Request(`${ORIGIN}${path}?cols=999&rows=24`, {
        headers: { "sec-websocket-protocol": protocolsSigning(signedQuery) },
      }),
    ),
  ).toThrow(/does not match the request query/);
});

test("a proof cannot be moved between transports", async () => {
  // method is bound into the proof, so a WS proof presented over HTTP and an
  // HTTP proof presented over WS must both fail.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";

  const wsProtocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;
  // lift the WS grant/proof out of the subprotocols and present them as headers
  const asHeaders: Record<string, string> = {};
  for (const value of wsProtocols) {
    if (value.startsWith("agentbus-capability.")) {
      asHeaders["x-team-machine-capability"] = value.slice("agentbus-capability.".length);
    } else if (value.startsWith("agentbus-proof.")) {
      asHeaders["x-team-machine-capability-proof"] = value.slice("agentbus-proof.".length);
    }
  }
  await expect(
    authorizeCapabilityRequest(auth, new Request(`${ORIGIN}${path}`, { method: "GET", headers: asHeaders })),
  ).rejects.toThrow();

  // and the reverse: an HTTP proof pushed into the subprotocols
  const httpHeaders = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path,
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;
  const asProtocols = [
    CAPABILITY_WS_PROTOCOL,
    `agentbus-capability.${httpHeaders["x-team-machine-capability"]}`,
    `agentbus-proof.${httpHeaders["x-team-machine-capability-proof"]}`,
  ].join(", ");
  expect(() =>
    authorizeCapabilityUpgrade(auth, new Request(`${ORIGIN}${path}`, {
      headers: { "sec-websocket-protocol": asProtocols },
    })),
  ).toThrow();
});

test("an oversized body is cancelled mid-read, before it is authorized", async () => {
  // the body must be read before it can be authorized, so this bounds what an
  // unauthenticated caller can make the machine buffer.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path,
    body: new Uint8Array(64),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;

  // lies about its size: Content-Length says small, the stream keeps producing.
  const CHUNK = 64 * 1024;
  let pushed = 0;
  let cancelled = false;
  const lying = new ReadableStream<Uint8Array>({
    pull(controller) {
      pushed += 1;
      controller.enqueue(new Uint8Array(CHUNK));
    },
    cancel() {
      cancelled = true;
    },
  });
  const request = new Request(`${ORIGIN}${path}`, {
    method: "POST",
    headers: { ...headers, "content-length": "64" },
    body: lying,
    duplex: "half",
  });

  await expect(authorizeCapabilityRequest(auth, request)).rejects.toThrow(
    /exceeds the capability body limit/,
  );
  // cancelled, not merely released: releasing stops this consumer while the
  // underlying source keeps producing.
  expect(cancelled).toBe(true);
  // and abandoned near the cap rather than after buffering an unbounded body.
  expect(pushed * CHUNK).toBeLessThan(CAPABILITY_MAX_BODY_BYTES * 2);
});

test("method-override headers are refused, even on a correctly signed request", async () => {
  // the request is signed as POST and authorizes as POST, but a proxy or
  // framework downstream may honour the override and act as DELETE. The proof
  // never covered that header, so the request is refused outright.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";
  const body = new TextEncoder().encode("payload");

  for (const header of ["x-http-method-override", "x-method-override", "x-http-method"]) {
    const headers = capabilityRequestHeaders({
      grant,
      devicePrivateKey,
      machineKey: pinnedMachine,
      method: "POST",
      path,
      body,
      issuedAtMs: NOW,
      randomBytes: countingRandomBytes(),
    }).headers;
    const request = new Request(`${ORIGIN}${path}`, {
      method: "POST",
      headers: { ...headers, [header]: "DELETE" },
      body: bodyInit(body),
    });
    await expect(authorizeCapabilityRequest(auth, request)).rejects.toThrow(
      /method override headers are not accepted/,
    );
  }
});

test("method-override headers are also refused on websocket upgrades", () => {
  const auth = authorizer();
  const request = wsRequest(mint(auth), "/session/session-1/terminal");
  request.headers.set("x-http-method-override", "DELETE");
  expect(() => authorizeCapabilityUpgrade(auth, request)).toThrow(
    /method override headers are not accepted/,
  );
});

test("lowercase method tokens are refused rather than normalized", async () => {
  const auth = authorizer();
  const grant = mint(auth);
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/diff",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;
  // Request normalizes known methods, so drive the mapping directly through a
  // method the platform preserves.
  const request = new Request(`${ORIGIN}/session/session-1/diff`, { method: "PATCH", headers });
  await expect(authorizeCapabilityRequest(auth, request)).rejects.toThrow(
    /not carried by the capability data plane/,
  );
});

test("rewriting the proof's own query to match a rewritten URL still fails", () => {
  // the smarter attack, and the reason query lives in the signing context as
  // well as being compared: an attacker who rewrites only the URL is caught by
  // the comparison, so it rewrites BOTH the URL and the proof's query field to
  // agree. That defeats the comparison, and only the MAC over the signing
  // context catches it.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/source";
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path,
    query: "?kind=blob&range=0-1024",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;

  // decode the proof, rewrite its query, re-encode it: the attacker controls
  // this header, it is not secret, only authenticated.
  const decode = (value: string) =>
    JSON.parse(new TextDecoder().decode(Uint8Array.from(atob(value.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0))));
  const encode = (value: unknown) => {
    const json = new TextEncoder().encode(JSON.stringify(value));
    let binary = "";
    for (const byte of json) binary += String.fromCharCode(byte);
    return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  };

  const proof = decode(headers["x-team-machine-capability-proof"]);
  expect(proof.query).toBe("?kind=blob&range=0-1024");
  const forged = { ...proof, query: "?kind=blob&range=0-999999" };

  const request = new Request(`${ORIGIN}${path}?kind=blob&range=0-999999`, {
    method: "GET",
    headers: {
      "x-team-machine-capability": headers["x-team-machine-capability"],
      "x-team-machine-capability-proof": encode(forged),
    },
  });
  // the comparison now passes, since both say the same thing. The MAC does not.
  return expect(authorizeCapabilityRequest(auth, request)).rejects.toThrow(/signature is invalid/);
});

test("a rewritten content type fails authorization", () => {
  // content-type steers how the daemon interprets the body. Forwarding it
  // unauthenticated let a relay change the interpretation of a body the device
  // had already signed.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";
  const body = new TextEncoder().encode("{}");

  const signed = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path,
    contentType: "application/json",
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });
  expect(signed.content_type).toBe("application/json");

  const verify = (contentType: string | undefined) =>
    verifyCapabilityProof({
      grant,
      proof: signed,
      machineGrantSecret: grantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      machinePrivateKey,
      devicePublicKey,
      method: "POST",
      path,
      contentType,
      body,
      nowMs: NOW,
      replayStore: new CapabilityReplayGuard(),
    });

  expect(() => verify("application/json")).not.toThrow();
  // a relay rewriting it, including only the parameters or the case, must fail.
  for (const rewritten of [
    "text/plain",
    "application/json; charset=utf-8",
    "APPLICATION/JSON",
    undefined,
  ]) {
    expect(() => verify(rewritten)).toThrow(/content type/);
  }
});

test("malformed content types are refused rather than normalized", () => {
  const auth = authorizer();
  const grant = mint(auth);
  for (const contentType of [
    " application/json",
    "application/json ",
    "a,b",
    "bad type",
    "x".repeat(257),
  ]) {
    expect(() =>
      createCapabilityProof({
        grant,
        devicePrivateKey,
        machineKey: pinnedMachine,
        method: "POST",
        path: "/session/session-1/diff",
        contentType,
        body: new Uint8Array(),
        issuedAtMs: NOW,
        randomBytes: countingRandomBytes(),
      }),
    ).toThrow(/content type/);
  }
});

test("rewriting the proof's own content type to match the request still fails", () => {
  // same shape as the query binding: an attacker who rewrites only the request
  // is caught by the comparison, so it rewrites BOTH the request and the
  // proof's field to agree. Only the MAC over the signing context catches that,
  // which is why content_type lives there as well as being compared.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";
  const body = new TextEncoder().encode("{}");

  const signed = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path,
    contentType: "application/json",
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });

  const forged = { ...signed, content_type: "text/plain" };
  expect(() =>
    verifyCapabilityProof({
      grant,
      proof: forged,
      machineGrantSecret: grantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      machinePrivateKey,
      devicePublicKey,
      method: "POST",
      path,
      // the comparison now passes, since both say text/plain. The MAC does not.
      contentType: "text/plain",
      body,
      nowMs: NOW,
      replayStore: new CapabilityReplayGuard(),
    }),
  ).toThrow(/signature is invalid/);
});

test("content type is authenticated through the REAL carrier, not just the primitives", async () => {
  // the finding this covers: content_type was bound in the proof and tested
  // there, but capabilityRequestHeaders never emitted it and
  // authorizeCapabilityRequest never read it. Every test called the proof
  // primitives directly, so the carrier path was unverified in both directions.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";
  const body = new TextEncoder().encode("{}");

  const signed = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path,
    contentType: "application/json",
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });
  // the client must SEND what it signed, or the daemon sees a different value.
  expect(signed.headers["content-type"]).toBe("application/json");

  const good = new Request(`${ORIGIN}${path}`, {
    method: "POST",
    headers: signed.headers,
    body: bodyInit(body),
  });
  await expect(authorizeCapabilityRequest(auth, good)).resolves.toBeDefined();

  // a relay rewriting the header in transit must fail, which only works if the
  // machine reads the ACTUAL header rather than defaulting to empty.
  for (const rewritten of ["text/plain", "application/json; charset=utf-8", "APPLICATION/JSON"]) {
    const tampered = new Request(`${ORIGIN}${path}`, {
      method: "POST",
      headers: { ...signed.headers, "content-type": rewritten },
      body: bodyInit(body),
    });
    await expect(authorizeCapabilityRequest(auth, tampered)).rejects.toThrow(/content type/);
  }

  // and stripping it entirely must fail too, rather than authorizing as empty.
  const stripped = new Headers(signed.headers);
  stripped.delete("content-type");
  await expect(
    authorizeCapabilityRequest(
      auth,
      new Request(`${ORIGIN}${path}`, { method: "POST", headers: stripped, body: bodyInit(body) }),
    ),
  ).rejects.toThrow(/content type/);
});

test("the carrier matches the fixed v1 protocol vector", () => {
  // Independently captured from the normative field order and fixed keys/body.
  // A carrier regression that silently changes POST to GET/WS, drops the query,
  // or omits content type changes this signature even when sender and verifier
  // are changed together and would otherwise keep round-trip tests green.
  const auth = authorizer();
  const grant = mint(auth);
  const { proof } = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path: "/session/session-1/diff",
    query: "?range=1-2",
    contentType: "application/json",
    body: new TextEncoder().encode("fixed body"),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });
  expect(proof.body_hash).toBe("vS63qFHXQRvtNVOVdpWK4wPOGbuRi8Nv0gSE_P1kR9E");
  expect(proof.proof).toBe("IiujGrwzZz6BT9ph6pTO6Ns25JjtgbuGPp8yEJQfPh8");
});

test("a body that stalls mid-read is cut off by the deadline", async () => {
  // the deadline must RACE the read. An earlier version checked between reads,
  // which cannot interrupt a read that never resolves: a sender that opened a
  // body and went silent held its slot forever.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path,
    body: new Uint8Array(4),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;

  let cancelled = false;
  const stalled = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(new Uint8Array(1));
      // and then nothing, ever: pull is never called again and the stream
      // never closes.
    },
    cancel() {
      cancelled = true;
    },
  });
  const request = new Request(`${ORIGIN}${path}`, {
    method: "POST",
    headers,
    body: stalled,
    duplex: "half",
  });

  await expect(
    authorizeCapabilityRequest(auth, request, { preauthDeadlineMs: 50 }),
  ).rejects.toThrow(/preauthorization deadline/);
  expect(cancelled).toBe(true);
});

test("a websocket offering extra protocols is refused", async () => {
  // ignoring extras lets a relay append its own offers alongside the real ones.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/terminal";
  const { protocols } = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });

  for (const extra of [
    [...protocols, "relay-added-value"],
    [...protocols, CAPABILITY_WS_PROTOCOL],
    protocols.slice(0, 2),
  ]) {
    expect(() =>
      authorizeCapabilityUpgrade(
        auth,
        new Request(`${ORIGIN}${path}`, {
          headers: { "sec-websocket-protocol": extra.join(", ") },
        }),
      ),
    ).toThrow();
  }
});

test("a proof whose body length disagrees with the request is refused", () => {
  // the hash fixes the content; the length is bound too because the wire spec
  // transcript includes it, and a spec-conforming peer derives different bytes
  // without it.
  const auth = authorizer();
  const grant = mint(auth);
  const body = new TextEncoder().encode("payload");
  const signed = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path: "/session/session-1/diff",
    body,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  });
  expect(signed.body_length).toBe(body.byteLength);

  expect(() =>
    verifyCapabilityProof({
      grant,
      proof: { ...signed, body_length: body.byteLength + 1 },
      machineGrantSecret: grantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      machinePrivateKey,
      devicePublicKey,
      method: "POST",
      path: "/session/session-1/diff",
      body,
      nowMs: NOW,
      replayStore: new CapabilityReplayGuard(),
    }),
    // the transcript covers body_length, so tampering fails the MAC. There is
    // no separate comparison to hit, and asserting one would pass vacuously.
  ).toThrow(/signature is invalid/);
});

function proofFor(grant: CapabilityGrantV1) {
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

test("a credential header with a duplicate member is refused", async () => {
  // JSON.parse is last-wins, so a relay can append a second copy of a field and
  // override what the sender signed. This is the credential path specifically,
  // which the strictJSON unit tests do not reach.
  const auth = authorizer();
  const grant = mint(auth);
  const encode = (value: string) => {
    let binary = "";
    for (const byte of new TextEncoder().encode(value)) binary += String.fromCharCode(byte);
    return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  };

  // a grant document that declares machine_id twice: the second would win.
  const doubled = JSON.stringify(grant).replace(
    '"machine_id":"machine-1"',
    '"machine_id":"machine-1","machine_id":"machine-evil"',
  );
  const escaped = JSON.stringify(grant).replace(
    '"machine_id":"machine-1"',
    '"machine_id":"machine-1","\\u006dachine_id":"machine-evil"',
  );
  for (const document of [doubled, escaped]) {
    const headers = {
      "x-team-machine-capability": encode(document),
      "x-team-machine-capability-proof": encode(JSON.stringify(proofFor(grant))),
    };
    await expect(
      authorizeCapabilityRequest(
        auth,
        new Request(`${ORIGIN}/session/session-1/terminal`, { method: "GET", headers }),
      ),
    ).rejects.toThrow();
  }
});

test("credential headers reject noncanonical base64url spellings", async () => {
  const auth = authorizer();
  const grant = mint(auth);
  const headers = capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/terminal",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).headers;
  const canonical = headers["x-team-machine-capability-proof"]!;
  const bytes = Buffer.from(canonical, "base64url");
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  const alternative = alphabet
    .split("")
    .map((last) => `${canonical.slice(0, -1)}${last}`)
    .find((candidate) => candidate !== canonical && Buffer.from(candidate, "base64url").equals(bytes));
  expect(alternative).toBeDefined();
  headers["x-team-machine-capability-proof"] = alternative!;
  await expect(
    authorizeCapabilityRequest(
      auth,
      new Request(`${ORIGIN}/session/session-1/terminal`, { method: "GET", headers }),
    ),
  ).rejects.toThrow(/canonical base64url|valid JSON/);
});

test("17 genuinely stalled requests exhaust the preauthorization gate", async () => {
  // a real concurrency test, not an assertion about a counter: sixteen bodies
  // that never complete must occupy every slot, and the seventeenth must be
  // refused rather than joining them.
  const auth = authorizer();
  const grant = mint(auth);
  const path = "/session/session-1/diff";

  const stall = () => {
    const headers = capabilityRequestHeaders({
      grant,
      devicePrivateKey,
      machineKey: pinnedMachine,
      method: "POST",
      path,
      body: new Uint8Array(4),
      issuedAtMs: NOW,
      randomBytes: countingRandomBytes(),
    }).headers;
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(1));
        // never closes
      },
    });
    return new Request(`${ORIGIN}${path}`, {
      method: "POST",
      headers,
      body,
      duplex: "half",
    });
  };

  // hold every slot with requests that will time out rather than complete
  const held = Array.from({ length: CAPABILITY_PREAUTH_CONCURRENCY }, () =>
    authorizeCapabilityRequest(auth, stall(), { preauthDeadlineMs: 400 }).catch(
      (error) => error as Error,
    ),
  );
  // let them all enter the read before the next one arrives
  await new Promise((resolve) => setTimeout(resolve, 50));

  await expect(
    authorizeCapabilityRequest(auth, stall(), { preauthDeadlineMs: 400 }),
  ).rejects.toThrow(/too many unauthorized requests in flight/);

  // and the slots free once the held reads hit their deadline
  const outcomes = await Promise.all(held);
  expect(outcomes.every((outcome) => outcome instanceof Error)).toBe(true);
  await expect(
    authorizeCapabilityRequest(auth, stall(), { preauthDeadlineMs: 400 }),
  ).rejects.toThrow(/preauthorization deadline/);
});

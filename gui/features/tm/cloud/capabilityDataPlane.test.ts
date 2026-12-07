import type { FetchRequest } from "../types";
import { x25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import { capabilityRequestHeaders, capabilityWebSocketProtocols } from "./capabilityCarrier";
import {
  CAPABILITY_REQUEST_STREAM_HEADER,
  CAPABILITY_RESPONSE_LENGTH_HEADER,
  CAPABILITY_STREAM_HEADER,
  CapabilityStreamGuards,
  createCapabilityDataPlane,
  decodeStreamDescriptorHeader,
  encodeStreamDescriptorHeader,
  parseCapabilityResponsePrelude,
} from "./capabilityDataPlane";
import { CapabilityStreamGuard, openCapabilityStream } from "./streamFraming";
import { CapabilityRecordReader, concat, encodeRecord } from "./capabilityRecords";
import { requestContextV1, responseStreamID, socketUpStreamID } from "./capabilityContext";
import { parseStrictJSON } from "./strictJSON";
import type { CapabilityProofV1 } from "./capabilityGrant";
import { deviceSharedSecret } from "./capabilityGrant";
import { CapabilityReplayGuard, type CapabilityGrantV1 } from "./capabilityGrant";
import { CapabilityAuthorizer, CapabilityGrantMemo } from "./capabilityMiddleware";
import { verifyPinnedMachineKey } from "./capabilityRoute";

const grantSecret = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 11 + 5) & 0xff);
const machinePublicKey = x25519.getPublicKey(machinePrivateKey);
const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 7 + 3) & 0xff);
const devicePublicKey = x25519.getPublicKey(devicePrivateKey);
const deviceFingerprint = encodeBase64URL(sha256(devicePublicKey));

const NOW = 1_800_000_000_000;
const TUNNEL = "https://machine-1.example.com";
const DAEMON = "http://127.0.0.1:7777";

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
    tunnel_origin: TUNNEL,
    tailscale_origins: [],
    machine_public_key: encodeBase64URL(machinePublicKey),
    encryption_key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
    online: true,
    lease_expires_at_ms: NOW + 600_000,
  },
  pinned: machinePin,
});

function authority() {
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

/** Records what actually reached the daemon. */
/** Machine side of the DH, as the authority would provide it. */
const machineSecret = (fingerprint: string) =>
  fingerprint === deviceFingerprint
    ? x25519.getSharedSecret(machinePrivateKey, devicePublicKey)
    : undefined;

/** Device side, used to decode what the sidecar frames back. */
const deviceSecret = () => deviceSharedSecret({ devicePrivateKey, machineKey: pinnedMachine });

function plane(overrides: {
  readonly authority?: ReturnType<typeof authority>;
  readonly fetch?: FetchRequest;
  readonly daemonOrigin?: string;
  readonly onRefused?: (error: unknown) => void;
  readonly streamGuards?: CapabilityStreamGuards;
  readonly now?: () => number;
}) {
  return createCapabilityDataPlane({
    authority: overrides.authority ?? authority(),
    daemonOrigin: overrides.daemonOrigin ?? DAEMON,
    sharedSecret: machineSecret,
    randomBytes: countingRandomBytes(),
    now: overrides.now ?? (() => NOW),
    streamGuards: overrides.streamGuards ?? new CapabilityStreamGuards(),
    fetch: overrides.fetch,
    onRefused: overrides.onRefused,
  });
}

/**
 * Reference device reader: the real client contract.
 *
 * Reads records, treats record 0 as the authenticated prelude carrying status
 * and metadata, and requires a final record. Fed in arbitrary transport chunks
 * so the record layer is genuinely exercised rather than assumed.
 */
async function readSealed(
  response: Response,
  grant: CapabilityGrantV1,
  proof: CapabilityProofV1,
  chunkSize = 7,
) {
  const descriptor = decodeStreamDescriptorHeader(response.headers.get(CAPABILITY_STREAM_HEADER)!);
  // the device computes the expected stream id itself; it never takes the
  // relay's word for which request this response belongs to.
  const expected = responseStreamID(requestContextV1({ grant, proof, carrier: "http" }));
  expect(descriptor.stream_id).toBe(expected);

  const decoder = new CapabilityStreamGuard().openDecoder({
    grant,
    descriptor,
    sharedSecret: deviceSecret(),
  });
  const reader = new CapabilityRecordReader();
  const wire = new Uint8Array(await response.arrayBuffer());

  let prelude: { status: number; headers: Record<string, string> } | undefined;
  const body: Uint8Array[] = [];
  let sawFinal = false;
  for (let offset = 0; offset < wire.byteLength; offset += chunkSize) {
    for (const frame of reader.push(wire.slice(offset, offset + chunkSize))) {
      const { plaintext, final } = decoder.decode(frame);
      if (!prelude) prelude = parseCapabilityResponsePrelude(plaintext);
      else body.push(plaintext);
      if (final) sawFinal = true;
    }
  }
  reader.finish();
  if (!sawFinal) throw new Error("response truncated before its final record");
  decoder.finish();
  return { prelude: prelude!, body: new TextDecoder().decode(concat(body)) };
}

/** Builds an authorized socket the way the Bun.serve callback would. */
function socketOffer(grant: CapabilityGrantV1, path = "/api/sessions/session-1/terminal") {
  return capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: socketProofRandomBytes,
  });
}

function authorizedSocket(auth: ReturnType<typeof authority>, grant: CapabilityGrantV1) {
  const path = "/api/sessions/session-1/terminal";
  const offer = socketOffer(grant, path);
  const socket = plane({ authority: auth }).authorizeSocket(
    new Request(`${TUNNEL}${path}`, {
      headers: { upgrade: "websocket", "sec-websocket-protocol": offer.protocols.join(", ") },
    }),
  );
  return { socket, proof: offer.proof };
}

function spyFetch() {
  const seen: Request[] = [];
  const fetchImpl = async (input: RequestInfo | URL) => {
    const request = input instanceof Request ? input : new Request(input);
    seen.push(request);
    return new Response("daemon ok", { status: 200 });
  };
  return { seen, fetchImpl };
}

function mint(auth: CapabilityAuthorizer, commandID = "command-1") {
  return auth.mint({
    commandID,
    grantID: "grant-1",
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: "session-1",
    scope: { methods: ["GET", "POST", "WS"], path_prefix: "/api/sessions/session-1" },
    lifetimeMs: 60_000,
  });
}

function signedWith(
  grant: CapabilityGrantV1,
  method: "GET" | "POST",
  path: string,
  body: Uint8Array,
  query = "",
) {
  return capabilityRequestHeaders({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method,
    path,
    query,
    body,
    issuedAtMs: NOW,
    randomBytes: httpProofRandomBytes,
  });
}

const httpProofRandomBytes = countingRandomBytes();
const socketProofRandomBytes = countingRandomBytes();

const signedHeaders = (...args: Parameters<typeof signedWith>) => signedWith(...args).headers;

function encryptedPost(
  grant: CapabilityGrantV1,
  path: string,
  plaintext: Uint8Array,
  options: {
    readonly final?: boolean;
    readonly direction?: "device-to-machine" | "machine-to-device";
  } = {},
) {
  const stream = openCapabilityStream({
    grant,
    streamID: "http-request:AQIDBAUGBwgJCgsM",
    direction: options.direction ?? "device-to-machine",
    sharedSecret: deviceSecret(),
    randomBytes: (length) =>
      Uint8Array.from({ length }, (_, index) => (index * 13 + 17) & 0xff),
  });
  const body = encodeRecord(
    stream.encoder.encode(plaintext, { final: options.final ?? true }),
  );
  const signed = signedWith(grant, "POST", path, body);
  return {
    body,
    proof: signed.proof,
    headers: {
      ...signed.headers,
      [CAPABILITY_REQUEST_STREAM_HEADER]: encodeStreamDescriptorHeader(
        stream.descriptor,
      ),
    },
  };
}

test("an unauthorized request never reaches the daemon", async () => {
  const { seen, fetchImpl } = spyFetch();
  const { handle } = plane({ fetch: fetchImpl });

  const response = await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, { method: "GET" }),
  );
  expect(response.status).toBe(403);
  // the property that matters: nothing was proxied, not merely that the caller
  // saw an error.
  expect(seen).toHaveLength(0);
});

test("only the Team Machine capability header authorizes plaintext forwarding", async () => {
  const { seen, fetchImpl } = spyFetch();
  const auth = authority();
  const grant = mint(auth);
  const { handle } = plane({ authority: auth, fetch: fetchImpl });
  const body = new TextEncoder().encode("payload");
  const request = encryptedPost(
    grant,
    "/api/sessions/session-1/diff",
    body,
  );

  const headers = new Headers(request.headers);
  const proof = headers.get("x-team-machine-capability-proof")!;
  headers.delete("x-team-machine-capability-proof");
  headers.set("x-agentbus-capability-proof", proof);
  const send = () => handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, {
      method: "POST",
      headers,
      body: request.body.slice().buffer as ArrayBuffer,
    }),
  );
  expect((await send()).status).toBe(403);
  expect(seen).toHaveLength(0);

  headers.delete("x-agentbus-capability-proof");
  headers.set("x-team-machine-capability-proof", proof);
  expect((await send()).status).toBe(200);
  expect(new TextDecoder().decode(request.body)).not.toContain("payload");
  expect(seen).toHaveLength(1);
  expect(new URL(seen[0].url).origin).toBe(DAEMON);
  expect(await seen[0].text()).toBe("payload");
});

test("POST request streams fail closed before reaching the daemon", async () => {
  for (const kind of ["missing", "truncated", "wrong-direction"] as const) {
    const { seen, fetchImpl } = spyFetch();
    const auth = authority();
    const grant = mint(auth);
    const { handle } = plane({ authority: auth, fetch: fetchImpl });
    const path = "/api/sessions/session-1/diff";
    const plaintext = new TextEncoder().encode("personal data");
    let request: { body: Uint8Array; headers: Record<string, string> };
    if (kind === "missing") {
      const signed = signedWith(grant, "POST", path, plaintext);
      request = { body: plaintext, headers: signed.headers };
    } else {
      const encrypted = encryptedPost(grant, path, plaintext, {
        final: kind !== "truncated",
        direction:
          kind === "wrong-direction" ? "machine-to-device" : "device-to-machine",
      });
      request = { body: encrypted.body, headers: encrypted.headers };
    }
    const response = await handle(
      new Request(`${TUNNEL}${path}`, {
        method: "POST",
        headers: request.headers,
        body: request.body.slice().buffer as ArrayBuffer,
      }),
    );
    expect(response.status).toBe(403);
    expect(seen).toHaveLength(0);
  }
});

test("GET requests reject an injected request-stream descriptor", async () => {
  const { seen, fetchImpl } = spyFetch();
  const auth = authority();
  const grant = mint(auth);
  const path = "/api/sessions/session-1/diff";
  const stream = encryptedPost(grant, path, new Uint8Array());
  const signed = signedWith(grant, "GET", path, new Uint8Array());
  const response = await plane({ authority: auth, fetch: fetchImpl }).handle(
    new Request(`${TUNNEL}${path}`, {
      headers: {
        ...signed.headers,
        [CAPABILITY_REQUEST_STREAM_HEADER]:
          stream.headers[CAPABILITY_REQUEST_STREAM_HEADER],
      },
    }),
  );
  expect(response.status).toBe(403);
  expect(seen).toHaveLength(0);
});

test("the daemon response comes back encrypted and the device can read it", async () => {
  // the direction the possession proof does NOT cover. A response returned raw
  // is readable and modifiable by the relay, so the plane would authorize
  // requests while failing the end-to-end requirement.
  const secret = "diff --git a/secret.ts b/secret.ts";
  const fetchImpl = async () => new Response(secret, { status: 200 });
  const auth = authority();
  const grant = mint(auth);
  const { handle } = plane({ authority: auth, fetch: fetchImpl });

  const signed = signedWith(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array());
  const response = await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, { method: "GET", headers: signed.headers }),
  );

  const descriptor = response.headers.get(CAPABILITY_STREAM_HEADER);
  expect(descriptor).not.toBeNull();
  expect(response.headers.get("x-agentbus-stream")).toBeNull();

  // the relay sees ciphertext...
  const onWire = new Uint8Array(await response.clone().arrayBuffer());
  expect(new TextDecoder().decode(onWire)).not.toContain("secret.ts");
  // ...and the device, holding the DH secret, reads the original, including the
  // status which now travels inside the cipher rather than a plaintext header.
  const read = await readSealed(response, grant, signed.proof);
  expect(read.body).toBe(secret);
  expect(read.prelude.status).toBe(200);
});

test("a multi-record response streams without buffering the complete daemon body", async () => {
  const first = new Uint8Array(1_048_576).fill(65);
  const second = new Uint8Array([66]);
  let pulls = 0;
  const upstream = new ReadableStream<Uint8Array>({
    pull(controller) {
      pulls += 1;
      if (pulls === 1) controller.enqueue(first);
      else if (pulls === 2) controller.enqueue(second);
      else controller.close();
    },
  });
  const auth = authority();
  const grant = mint(auth);
  const signed = signedWith(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array());
  const { handle } = plane({
    authority: auth,
    fetch: (async () =>
      new Response(upstream, {
        status: 200,
        headers: { "content-length": String(first.byteLength + second.byteLength) },
      })),
  });

  const response = await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, { headers: signed.headers }),
  );
  expect(pulls).toBeLessThanOrEqual(2);
  const wire = new Uint8Array(await response.clone().arrayBuffer());
  expect(Number(response.headers.get(CAPABILITY_RESPONSE_LENGTH_HEADER))).toBe(wire.byteLength);
  const decoded = await readSealed(response, grant, signed.proof, 64 * 1024);
  expect(decoded.body.length).toBe(first.byteLength + second.byteLength);
  expect(decoded.body.at(-1)).toBe("B");
});

test("authenticated response metadata refuses content-length and no-body contradictions", async () => {
  for (const upstream of [
    new Response("abc", { status: 200, headers: { "content-length": "5" } }),
    {
      status: 204,
      headers: new Headers(),
      body: new Response("not empty").body,
    } as Response,
  ]) {
    const auth = authority();
    const grant = mint(auth);
    const signed = signedWith(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array());
    const { handle } = plane({
      authority: auth,
      fetch: async () => upstream,
    });
    const response = await handle(
      new Request(`${TUNNEL}/api/sessions/session-1/diff`, { headers: signed.headers }),
    );
    await expect(readSealed(response, grant, signed.proof)).rejects.toThrow(/content length/);
  }
});

test("a no-body status refuses a nonzero authenticated content-length", async () => {
  const auth = authority();
  const grant = mint(auth);
  const signed = signedWith(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array());
  const { handle } = plane({
    authority: auth,
    fetch: (async () =>
      ({ status: 204, headers: new Headers({ "content-length": "3" }), body: null }) as Response
    ),
  });
  const response = await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, { headers: signed.headers }),
  );
  expect(response.status).toBe(403);
  expect(await response.text()).toBe("forbidden");
});

test("the sidecar never follows a daemon redirect", async () => {
  // src/serve.rs rewrite_proxy_location passes foreign-origin Location values
  // through, so following one would send this sidecar to an arbitrary origin
  // still carrying the identity headers the daemon trusts.
  const seen: string[] = [];
  const fetchImpl = async (input: RequestInfo | URL) => {
    const request = input instanceof Request ? input : new Request(input);
    seen.push(new URL(request.url).origin);
    if (seen.length === 1) {
      return new Response(null, { status: 302, headers: { location: "https://attacker.example/x" } });
    }
    return new Response("should never be reached", { status: 200 });
  };

  const auth = authority();
  const grant = mint(auth);
  const { handle } = plane({ authority: auth, fetch: fetchImpl });
  await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, {
      method: "GET",
      headers: signedHeaders(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array()),
    }),
  );

  expect(seen).toEqual([DAEMON]);
  expect(seen).not.toContain("https://attacker.example");
});

test("the loopback request is built with redirects disabled", () => {
  // following is what the real fetch would do by default, and the spy above
  // cannot demonstrate that, so assert the mode on the outgoing request: it is
  // the contract this module actually controls.
  const captured: Request[] = [];
  const fetchImpl = async (input: RequestInfo | URL) => {
    captured.push(input instanceof Request ? input : new Request(input));
    return new Response("ok", { status: 200 });
  };

  const auth = authority();
  const grant = mint(auth);
  const { handle } = plane({ authority: auth, fetch: fetchImpl });
  return handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, {
      method: "GET",
      headers: signedHeaders(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array()),
    }),
  ).then(() => {
    expect(captured).toHaveLength(1);
    expect(captured[0].redirect).toBe("manual");
  });
});

test("a non-loopback daemon origin is refused at construction", () => {
  // the sidecar forwards identity headers the daemon trusts, so pointing it
  // off-box would hand those to whatever answers.
  for (const origin of ["https://attacker.example", "http://10.0.0.5:7777", "http://example.com"]) {
    expect(() => plane({ daemonOrigin: origin })).toThrow(/loopback/);
  }
  expect(() => plane({ daemonOrigin: "http://127.0.0.1:7777" })).not.toThrow();
});

test("only allowlisted headers reach the daemon", async () => {
  const { seen, fetchImpl } = spyFetch();
  const auth = authority();
  const grant = mint(auth);
  const { handle } = plane({ authority: auth, fetch: fetchImpl });

  await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, {
      method: "GET",
      headers: {
        ...signedHeaders(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array()),
        accept: "application/json",
        // none of these are covered by the proof, and the daemon may act on them
        authorization: "Bearer daemon-token",
        cookie: "session=stolen",
        range: "bytes=0-99",
        "x-forwarded-for": "1.2.3.4",
        "x-original-url": "/api/sessions/other/diff",
        connection: "keep-alive",
        "x-team-machine-authorized-device": "attacker-fingerprint",
      },
    }),
  );

  const forwarded = seen[0].headers;
  expect(forwarded.get("accept")).toBeNull();
  for (const blocked of ["authorization", "cookie", "range", "x-forwarded-for", "x-original-url"]) {
    expect(forwarded.get(blocked)).toBeNull();
  }
  // capability credentials never cross, and identity is synthesized not copied.
  expect(forwarded.get("x-team-machine-capability")).toBeNull();
  expect(forwarded.get("x-team-machine-authorized-device")).toBe(deviceFingerprint);
});

test("a websocket upgrade is authorized but never proxied by fetch", async () => {
  // fetch cannot return an upgraded socket or relay frames, so the request path
  // refuses upgrades outright and the caller owns server.upgrade.
  const { seen, fetchImpl } = spyFetch();
  const auth = authority();
  const grant = mint(auth);
  const { handle, authorizeSocket } = plane({ authority: auth, fetch: fetchImpl });
  const path = "/api/sessions/session-1/terminal";
  const protocols = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    path,
    issuedAtMs: NOW,
    randomBytes: countingRandomBytes(),
  }).protocols;
  // carries BOTH a valid HTTP capability and the upgrade header, so without an
  // explicit guard the request path would authorize it and hand it to fetch,
  // which cannot upgrade a socket and would simply hang.
  const smuggled = new Request(`${TUNNEL}${path}`, {
    method: "GET",
    headers: {
      ...signedHeaders(grant, "GET", path, new Uint8Array()),
      upgrade: "websocket",
    },
  });
  const viaRequestPath = await handle(smuggled);
  expect(viaRequestPath.status).toBe(403);
  expect(seen).toHaveLength(0);

  const upgrade = new Request(`${TUNNEL}${path}`, {
    headers: { upgrade: "websocket", "sec-websocket-protocol": protocols.join(", ") },
  });

  const socket = authorizeSocket(upgrade);
  expect(socket.authorization.sessionID).toBe("session-1");
  // the accepted subprotocol is the stable token, never the grant.
  expect(socket.responseProtocol).toBe("agentbus.v1");
  expect(socket.responseProtocol).not.toContain(grant.mac);
});

test("per-grant HTTP contexts refuse at capacity and release on cancel", async () => {
  const auth = authority();
  const grant = mint(auth);
  const stalled = () =>
    new Response(
      new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(new Uint8Array([1]));
        },
      }),
    );
  const { handle } = plane({
    authority: auth,
    fetch: async () => stalled(),
  });
  const responses: Response[] = [];
  for (let index = 0; index < 8; index++) {
    const signed = signedWith(
      grant,
      "GET",
      "/api/sessions/session-1/diff",
      new Uint8Array(),
      `?request=${index}`,
    );
    responses.push(
      await handle(
        new Request(`${TUNNEL}/api/sessions/session-1/diff?request=${index}`, {
          headers: signed.headers,
        }),
      ),
    );
  }
  const ninth = signedWith(
    grant,
    "GET",
    "/api/sessions/session-1/diff",
    new Uint8Array(),
    "?request=9",
  );
  expect(
    (
      await handle(
        new Request(`${TUNNEL}/api/sessions/session-1/diff?request=9`, {
          headers: ninth.headers,
        }),
      )
    ).status,
  ).toBe(403);

  await responses[0].body?.cancel();
  const tenth = signedWith(
    grant,
    "GET",
    "/api/sessions/session-1/diff",
    new Uint8Array(),
    "?request=10",
  );
  expect(
    (
      await handle(
        new Request(`${TUNNEL}/api/sessions/session-1/diff?request=10`, {
          headers: tenth.headers,
        }),
      )
    ).status,
  ).toBe(200);
  await Promise.all(responses.slice(1).map((response) => response.body?.cancel()));
});

test("socket codecs refuse at grant expiry and expose close deadlines", () => {
  let now = NOW;
  const auth = authority();
  const grant = mint(auth);
  const path = "/api/sessions/session-1/terminal";
  const offer = socketOffer(grant, path);
  const socket = plane({ authority: auth, now: () => now }).authorizeSocket(
    new Request(`${TUNNEL}${path}`, {
      headers: { upgrade: "websocket", "sec-websocket-protocol": offer.protocols.join(", ") },
    }),
  );
  expect(socket.expiresAtMs).toBe(grant.expires_at_ms);
  expect(socket.peerDescriptorDeadlineMs).toBe(NOW + 5_000);
  expect(socket.idleTimeoutMs).toBe(60_000);
  now = grant.expires_at_ms;
  expect(() => socket.encode(new Uint8Array(), { final: true })).toThrow(/expired/);
  expect(() => socket.acceptInbound(JSON.stringify(socket.descriptor))).toThrow(/closed|expired/);
});

test("stream guards are retained only through their signed grant lifetime", () => {
  const guards = new CapabilityStreamGuards();
  const first = guards.forGrant("grant-a", NOW + 100, NOW);
  expect(guards.forGrant("grant-a", NOW + 100, NOW + 50)).toBe(first);
  guards.forGrant("grant-b", NOW + 200, NOW + 100);
  expect(guards.size).toBe(1);
  expect(guards.forGrant("grant-a", NOW + 300, NOW + 101)).not.toBe(first);
  expect(guards.size).toBe(2);
  guards.clear();
  expect(guards.size).toBe(0);
});

test("per-grant socket contexts refuse at capacity and release explicitly", () => {
  const auth = authority();
  const grant = mint(auth);
  const path = "/api/sessions/session-1/terminal";
  const { authorizeSocket } = plane({ authority: auth });
  const open = () => {
    const offer = socketOffer(grant, path);
    return authorizeSocket(
      new Request(`${TUNNEL}${path}`, {
        headers: { upgrade: "websocket", "sec-websocket-protocol": offer.protocols.join(", ") },
      }),
    );
  };
  const first = open();
  const second = open();
  expect(() => open()).toThrow(/at capacity/);
  first.close();
  const replacement = open();
  replacement.close();
  second.close();
});

test("a real device encoder round-trips into the sidecar decoder", () => {
  // the contract this replaces was unimplementable: the sidecar fabricated the
  // device's descriptor, but openCapabilityStream always mints a fresh one and
  // the encoder is not constructible from outside it, so no device could ever
  // produce frames matching an invented descriptor. The device opens its own
  // stream and sends the descriptor; the sidecar accepts it once.
  const auth = authority();
  const grant = mint(auth);
  const { socket, proof } = authorizedSocket(auth, grant);

  // DEVICE side, using the same public API a phone would. The stream id is
  // derived from the device's own proof, so it matches what the sidecar
  // expects without either end trusting a relayed value.
  const context = requestContextV1({ grant, proof, carrier: "ws:agentbus.v1" });
  const device = openCapabilityStream({
    grant,
    streamID: socketUpStreamID(context),
    direction: "device-to-machine",
    sharedSecret: deviceSecret(),
    randomBytes: (length: number) =>
      Uint8Array.from({ length }, (_, index) => (index * 5 + 11) & 0xff),
  });

  const decode = socket.acceptInbound(JSON.stringify(device.descriptor));
  const typed = new TextEncoder().encode("ls -la\r");
  const frame = encodeRecord(device.encoder.encode(typed, { final: false }));

  // terminal input is not readable by whatever relays the socket...
  expect(new TextDecoder().decode(frame)).not.toContain("ls -la");
  // ...and the sidecar recovers exactly what was typed.
  expect(new TextDecoder().decode(decode.push(frame)[0].plaintext)).toBe("ls -la\r");

  // ordering still holds across the accepted stream.
  const second = encodeRecord(
    device.encoder.encode(new TextEncoder().encode("pwd\r"), { final: true }),
  );
  expect(new TextDecoder().decode(decode.push(second)[0].plaintext)).toBe("pwd\r");
  expect(() => decode.finish()).not.toThrow();
});

test("the sidecar frames terminal output the device can read", () => {
  const auth = authority();
  const grant = mint(auth);
  const { socket } = authorizedSocket(auth, grant);

  const record = socket.encode(new TextEncoder().encode("$ whoami\r\n"), { final: false });
  expect(new TextDecoder().decode(record)).not.toContain("whoami");

  const deviceSide = new CapabilityStreamGuard().openDecoder({
    grant,
    descriptor: socket.descriptor,
    sharedSecret: deviceSecret(),
  });
  const frames = new CapabilityRecordReader().push(record);
  expect(frames).toHaveLength(1);
  expect(new TextDecoder().decode(deviceSide.decode(frames[0]).plaintext)).toBe("$ whoami\r\n");
});

test("an inbound descriptor is accepted exactly once, and only device-to-machine", () => {
  const auth = authority();
  const grant = mint(auth);
  const { socket, proof } = authorizedSocket(auth, grant);
  const context = requestContextV1({ grant, proof, carrier: "ws:agentbus.v1" });
  const device = openCapabilityStream({
    grant,
    streamID: socketUpStreamID(context),
    direction: "device-to-machine",
    sharedSecret: deviceSecret(),
    randomBytes: (length: number) =>
      Uint8Array.from({ length }, (_, index) => (index * 5 + 11) & 0xff),
  });

  expect(() => socket.acceptInbound(JSON.stringify(device.descriptor))).not.toThrow();
  // re-presenting it would let a relay replay a captured inbound stream.
  expect(() => socket.acceptInbound(JSON.stringify(device.descriptor))).toThrow(/already accepted/);

  // and the sidecar's own outbound descriptor is not a valid inbound one.
  const fresh = authorizedSocket(auth, mint(auth, "command-2")).socket;
  expect(() => fresh.acceptInbound(JSON.stringify(fresh.descriptor))).toThrow(/device-to-machine/);
});

test("an unauthorized socket yields no codec at all", () => {
  const { authorizeSocket } = plane({});
  expect(() =>
    authorizeSocket(new Request(`${TUNNEL}/api/sessions/session-1/terminal`, {
      headers: { upgrade: "websocket" },
    })),
  ).toThrow();
});

test("a refusal gives the caller no status or body oracle, and logs machine-side", async () => {
  const auth = authority();
  const grant = mint(auth);
  const refusals: unknown[] = [];
  const { handle } = plane({
    authority: auth,
    fetch: spyFetch().fetchImpl,
    onRefused: (error) => refusals.push(error),
  });
  const path = "/api/sessions/session-1/diff";

  // spend a proof so the third case is a genuine replay rather than a fresh
  // valid request, which would simply succeed.
  const spent = signedHeaders(grant, "GET", path, new Uint8Array());
  expect((await handle(new Request(`${TUNNEL}${path}`, { method: "GET", headers: spent }))).status).toBe(200);

  const bodies: string[] = [];
  for (const request of [
    new Request(`${TUNNEL}${path}`, { method: "GET" }),
    new Request(`${TUNNEL}/api/sessions/session-1/source`, {
      method: "GET",
      headers: signedHeaders(grant, "GET", path, new Uint8Array()),
    }),
    new Request(`${TUNNEL}${path}`, { method: "GET", headers: spent }),
  ]) {
    const response = await handle(request);
    bodies.push(`${response.status}:${await response.text()}`);
  }
  // absent, out of scope and replayed are indistinguishable in status and body.
  // Timing is NOT equalised and the module says so rather than overclaiming.
  expect(new Set(bodies).size).toBe(1);
  expect(bodies[0]).toBe("403:forbidden");
  // the operator does get the detail, which the previous version only claimed.
  expect(refusals).toHaveLength(3);
});

test("a descriptor from another request context cannot open the inbound stream", () => {
  // a relay holding a descriptor from a different upgrade presents it here.
  // The stream id check refuses it early; the key derivation would refuse it
  // anyway, since a different context derives a different key. This pins the
  // behaviour rather than either mechanism.
  const auth = authority();
  const grantA = mint(auth, "command-a");
  const grantB = mint(auth, "command-b");
  const a = authorizedSocket(auth, grantA);
  const b = authorizedSocket(auth, grantB);

  const contextB = requestContextV1({
    grant: grantB,
    proof: b.proof,
    carrier: "ws:agentbus.v1",
  });
  const foreign = openCapabilityStream({
    grant: grantB,
    streamID: socketUpStreamID(contextB),
    direction: "device-to-machine",
    sharedSecret: deviceSecret(),
    randomBytes: (length: number) =>
      Uint8Array.from({ length }, (_, index) => (index * 9 + 5) & 0xff),
  });

  // socket A must not accept a stream opened for socket B.
  expect(() => a.socket.acceptInbound(JSON.stringify(foreign.descriptor))).toThrow();

  // and even if it somehow did, B's frames must not decode under A's context.
  const contextA = requestContextV1({
    grant: grantA,
    proof: a.proof,
    carrier: "ws:agentbus.v1",
  });
  expect(socketUpStreamID(contextA)).not.toBe(socketUpStreamID(contextB));
});

test("a daemon body shorter than its content-length never reaches the device as final", async () => {
  // the finding: the final record was emitted BEFORE the length check, so a
  // short body arrived inside an AUTHENTICATED final record and the device
  // accepted a truncated response as complete. The sidecar was signing off on
  // exactly the truncation the final flag exists to prevent.
  const auth = authority();
  const grant = mint(auth);
  const short = new TextEncoder().encode("abc");
  const fetchImpl = (async () =>
    new Response(short.slice().buffer as ArrayBuffer, {
      status: 200,
      // claims five bytes, sends three.
      headers: { "content-type": "text/plain", "content-length": "5" },
    }));

  const { handle } = plane({ authority: auth, fetch: fetchImpl });
  const signed = signedWith(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array());
  const response = await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, { method: "GET", headers: signed.headers }),
  );
  // a second identical exchange, since reading a body consumes it
  const signed2 = signedWith(grant, "GET", "/api/sessions/session-1/diff", new Uint8Array());
  const response2 = await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, { method: "GET", headers: signed2.headers }),
  );

  // reading it must fail...
  await expect(readSealed(response, grant, signed.proof)).rejects.toThrow();

  // ...but that alone does not prove the fix: the stream errors either way.
  // What matters is whether an AUTHENTICATED final record was handed over
  // before the error, because the device would accept that as a complete body.
  const descriptor = decodeStreamDescriptorHeader(response2.headers.get(CAPABILITY_STREAM_HEADER)!)
  const decoder = new CapabilityStreamGuard().openDecoder({
    grant,
    descriptor,
    sharedSecret: deviceSecret(),
  });
  const reader = new CapabilityRecordReader();
  const streamReader = response2.body!.getReader();
  let sawFinal = false;
  try {
    for (;;) {
      const { done, value } = await streamReader.read();
      if (done) break;
      for (const frame of reader.push(value)) {
        if (decoder.decode(frame).final) sawFinal = true;
      }
    }
  } catch {
    // the stream errors; what already arrived is what we are inspecting.
  }
  expect(sawFinal).toBe(false);
});

test("a malformed inbound descriptor consumes the one accept slot", () => {
  // marking accepted only on success left a retry loop: a caller could try a
  // malformed descriptor, catch, and present another on the same socket,
  // defeating the one-descriptor rule.
  const auth = authority();
  const grant = mint(auth);
  const { socket, proof } = authorizedSocket(auth, grant);

  expect(() => socket.acceptInbound("not a descriptor")).toThrow();

  // the slot is spent, even though the first attempt failed.
  const context = requestContextV1({ grant, proof, carrier: "ws:agentbus.v1" });
  const valid = openCapabilityStream({
    grant,
    streamID: socketUpStreamID(context),
    direction: "device-to-machine",
    sharedSecret: deviceSecret(),
    randomBytes: (length: number) => Uint8Array.from({ length }, (_, i) => (i * 5 + 11) & 0xff),
  });
  expect(() => socket.acceptInbound(JSON.stringify(valid.descriptor))).toThrow(
    /already accepted/,
  );
});

test("a refusal carries no-store and a real content type", async () => {
  // a cacheable refusal can be served back by an intermediary in place of a
  // later legitimate response.
  const { handle } = plane({});
  const response = await handle(
    new Request(`${TUNNEL}/api/sessions/session-1/diff`, { method: "GET" }),
  );
  expect(response.status).toBe(403);
  expect(response.headers.get("cache-control")).toBe("no-store");
  expect(response.headers.get("content-type")).toContain("text/plain");
});

test("a binary descriptor message is refused; V1 requires text", () => {
  // after the handshake every binary message is a record, so accepting a binary
  // descriptor makes "record or descriptor" ambiguous to the receiver.
  const auth = authority();
  const grant = mint(auth);
  const { socket, proof } = authorizedSocket(auth, grant);
  const context = requestContextV1({ grant, proof, carrier: "ws:agentbus.v1" });
  const device = openCapabilityStream({
    grant,
    streamID: socketUpStreamID(context),
    direction: "device-to-machine",
    sharedSecret: deviceSecret(),
    randomBytes: (length: number) => Uint8Array.from({ length }, (_, i) => (i * 5 + 11) & 0xff),
  });

  const asBinary = new TextEncoder().encode(JSON.stringify(device.descriptor));
  expect(() => socket.acceptInbound(asBinary as unknown as string)).toThrow(/text message/);
});

test("strict parsing is load-bearing on every production metadata path", () => {
  // this is where strict parsing is load-bearing rather than defence in depth.
  // The prelude is not a MAC'd document on its own, so last-wins duplicate
  // resolution would let a relay append a second status and have it win.
  const honest = '{"version":1,"status":200,"headers":{}}';
  const doubled = '{"version":1,"status":200,"headers":{},"status":403}';
  expect(() => parseCapabilityResponsePrelude(new TextEncoder().encode(honest))).not.toThrow();
  expect(() => parseCapabilityResponsePrelude(new TextEncoder().encode(doubled))).toThrow(
    /duplicate member/,
  );
  expect(() =>
    parseCapabilityResponsePrelude(
      new TextEncoder().encode('{"version":1,"status":200,"\\u0073tatus":403,"headers":{}}'),
    ),
  ).toThrow(/duplicate member/);
  // and ordinary parsing is exactly what would have let it through
  expect((JSON.parse(doubled) as { status: number }).status).toBe(403);

  const encodeHeader = (value: string) =>
    Buffer.from(value, "utf8").toString("base64url");
  expect(() =>
    decodeStreamDescriptorHeader(encodeHeader('{"a":1,"\\u0061":2}')),
  ).toThrow(/duplicate member/);

  const auth = authority();
  const grant = mint(auth);
  const { socket } = authorizedSocket(auth, grant);
  expect(() => socket.acceptInbound('{"a":1,"\\u0061":2}')).toThrow(/duplicate member/);
});

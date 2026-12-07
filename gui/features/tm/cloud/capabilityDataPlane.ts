import type { FetchRequest } from "../types";
import {
  authorizeCapabilityRequest,
  authorizeCapabilityUpgrade,
  CAPABILITY_MAX_BODY_BYTES,
  type CapabilityAuthorizing,
} from "./capabilityCarrier";
import type { CapabilityGrantV1 } from "./capabilityGrant";
import { CAPABILITY_WS_PROTOCOL } from "./capabilityCarrier";
import { parseStrictJSON } from "./strictJSON";
import {
  requestContextV1,
  responseStreamID,
  socketDownStreamID,
  socketUpStreamID,
} from "./capabilityContext";
import {
  CAPABILITY_CONTENT_READER_HEADER,
  type CapabilityAuthorization,
} from "./capabilityMiddleware";
import {
  CAPABILITY_RECORD_OVERHEAD_BYTES,
  CapabilityRecordReader,
  concat,
  encodeRecord,
} from "./capabilityRecords";
import {
  CAPABILITY_STREAM_MAX_CHUNK_BYTES,
  CapabilityStreamGuard,
  openCapabilityStream,
  parseCapabilityStreamDescriptor,
  type CapabilityStreamDescriptorV1,
} from "./streamFraming";

// The machine's data sidecar: the tunnel terminates here, this authorizes, and
// only then does anything reach the Rust daemon on loopback.
//
//   phone -> tunnel -> THIS sidecar -> loopback Rust daemon
//
// The daemon serves the endpoints but speaks no capability crypto and must not
// learn any. One TypeScript implementation of grants, proofs and framing is the
// decisive invariant: a second one in Rust would have to agree byte-for-byte on
// every signing context forever.
//
// TWO DIRECTIONS, and both matter. The possession proof authenticates the
// REQUEST. It says nothing about the response, so a daemon response returned
// raw is readable and modifiable by the relay in between. Everything flowing
// back to the device is therefore framed with the capability stream cipher, and
// the device decodes it with the same primitives. A sidecar that authorized
// requests and returned plaintext would satisfy the authorization requirement
// while failing the end-to-end one.
//
// THIS MODULE DOES NOT PROXY WEBSOCKETS. `fetch` cannot return an upgraded
// socket or relay frames; a handshake forwarded that way simply hangs. The
// Bun.serve callback owns `server.upgrade` and the bidirectional relay, and
// calls in here to authorize and to get the codec for the bytes it relays.

export const CAPABILITY_STREAM_HEADER = "x-team-machine-stream";
export const CAPABILITY_REQUEST_STREAM_HEADER = "x-team-machine-request-stream";
export const CAPABILITY_RESPONSE_LENGTH_HEADER = "x-team-machine-response-length";

/** Response metadata the device needs to interpret a body. Everything else is dropped. */
const PRELUDE_HEADERS = [
  "accept-ranges",
  "cache-control",
  "content-disposition",
  "content-language",
  "content-type",
  "content-length",
  "content-range",
  "etag",
  "last-modified",
  "location",
  "set-cookie",
  "vary",
] as const;
const HTTP_RESPONSE_DEADLINE_MS = 5 * 60 * 1000;
export const SOCKET_DESCRIPTOR_DEADLINE_MS = 5_000;
export const SOCKET_FIRST_RECORD_DEADLINE_MS = 10_000;
export const SOCKET_IDLE_TIMEOUT_MS = 60_000;
export const CAPABILITY_HTTP_CONTEXTS_PER_GRANT = 8;
export const CAPABILITY_SOCKET_CONTEXTS_PER_GRANT = 2;
/**
 * Leaves room for the eight record headers/tags needed to encrypt a body at
 * the protocol's one-megabyte chunk size under the unauthenticated wire cap.
 */
export const CAPABILITY_REQUEST_MAX_PLAINTEXT_BYTES =
  CAPABILITY_MAX_BODY_BYTES - 16 * 30;
const STREAM_DESCRIPTOR_HEADER_MAX_BYTES = 1_024;
const SOCKET_DESCRIPTOR_MAX_BYTES = 512;

export type CapabilityResponsePreludeV1 = {
  readonly version: 1;
  readonly status: number;
  readonly headers: Readonly<Record<string, string>>;
};

/** Machine-side shared secret for a device, from the authority that holds the keys. */
export type SharedSecretLookup = (deviceKeyFingerprint: string) => Uint8Array | undefined;

export type CapabilityDataPlaneConfig = {
  /** Pass `Pick<MachineCapabilityAuthority, "authorize">`; this file never mints. */
  readonly authority: CapabilityAuthorizing;
  /** Loopback origin of the Rust daemon. Must be a loopback host. */
  readonly daemonOrigin: string;
  /** Machine-owned credentials for the loopback daemon, never caller headers. */
  readonly daemonHeaders?: Readonly<Record<string, string>>;
  readonly sharedSecret: SharedSecretLookup;
  readonly randomBytes: (length: number) => Uint8Array;
  readonly now: () => number;
  /**
   * How long a socket may go without proof its peer is still there. Overridable
   * so a test can exercise a full idle window in milliseconds rather than the
   * production minute; production always uses `SOCKET_IDLE_TIMEOUT_MS`.
   */
  readonly idleTimeoutMs?: number;
  /**
   * Stream-replay state scoped to the GRANT, not the connection.
   *
   * A guard living only as long as one socket does not stop the attack it
   * exists for: on the next legitimate upgrade under the same still-live grant,
   * a relay suppresses the new descriptor, presents a captured one, and replays
   * old encrypted input. Pass one guard per grant, outliving individual
   * connections; it can be dropped when the grant expires.
   */
  readonly streamGuards: CapabilityStreamGuardRegistry;
  readonly fetch?: FetchRequest;
  /** Machine-side sink for refusal detail, which never reaches the caller. */
  readonly onRefused?: (error: unknown, request?: Request) => void;
};

/** Hands out the one guard for a grant. See CapabilityDataPlaneConfig.streamGuards. */
export type CapabilityStreamGuardRegistry = {
  forGrant(grantMac: string, expiresAtMs: number, nowMs: number): CapabilityStreamGuard;
};

/** In-memory registry retaining only guards for grants that are still live. */
export class CapabilityStreamGuards implements CapabilityStreamGuardRegistry {
  private readonly guards = new Map<
    string,
    { readonly guard: CapabilityStreamGuard; readonly expiresAtMs: number }
  >();

  forGrant(grantMac: string, expiresAtMs: number, nowMs: number): CapabilityStreamGuard {
    for (const [mac, entry] of this.guards) {
      if (entry.expiresAtMs <= nowMs) this.guards.delete(mac);
    }
    const existing = this.guards.get(grantMac);
    if (existing) return existing.guard;
    const guard = new CapabilityStreamGuard();
    this.guards.set(grantMac, { guard, expiresAtMs });
    return guard;
  }

  clear(): void {
    this.guards.clear();
  }

  get size(): number {
    return this.guards.size;
  }
}

export type AuthorizedSocket = {
  readonly authorization: CapabilityAuthorization;
  /** Echo this as the accepted subprotocol; never the grant-bearing value. */
  readonly responseProtocol: string;
  /** Send once, before any frame, so the device can build a matching decoder. */
  readonly descriptor: CapabilityStreamDescriptorV1;
  /** Frames daemon bytes for the device as one length-prefixed record. */
  readonly encode: (chunk: Uint8Array, options: { readonly final: boolean }) => Uint8Array;
  /** Emits an authenticated empty final record when the daemon half-closes. */
  readonly finishOutbound: () => Uint8Array;
  /**
   * Accepts the DEVICE's own inbound descriptor, once, and returns the decoder
   * for its frames.
   *
   * The device must open its own device-to-machine stream and send that
   * descriptor first. The sidecar cannot fabricate one for it: a descriptor
   * fixes a base nonce, `openCapabilityStream` deliberately mints a fresh one
   * every time, and the encoder is not constructible from outside that
   * function. Those are the defences against a second encoder reusing a live
   * nonce, so any design where one side invents the other's descriptor has no
   * valid implementation on the far end.
   *
   * Guarded to exactly one acceptance per socket, so a relay cannot re-present
   * a descriptor and replay a captured inbound stream.
   */
  /**
   * The device's descriptor, as a TEXT WebSocket message.
   *
   * Deliberately not accepting a binary frame: after the handshake every binary
   * message is a record, so a binary descriptor makes "record or descriptor"
   * ambiguous to the receiver.
   */
  readonly acceptInbound: (descriptorMessage: string) => AuthorizedSocketInbound;
  /** Release the admitted socket context after both directions finish or transport failure. */
  readonly close: () => void;
  readonly expiresAtMs: number;
  readonly peerDescriptorDeadlineMs: number;
  readonly idleTimeoutMs: number;
};

export type AuthorizedSocketInbound = {
  /** Accepts arbitrary binary transport chunks and yields authenticated plaintext chunks. */
  readonly push: (chunk: Uint8Array) => readonly {
    readonly plaintext: Uint8Array;
    readonly final: boolean;
  }[];
  /** Must be called on transport EOF; any missing final record fails closed. */
  readonly finish: () => void;
  readonly isClosed: () => boolean;
  readonly recordDeadlineAtMs: () => number | undefined;
};

export function createCapabilityDataPlane(config: CapabilityDataPlaneConfig) {
  const daemon = new URL(config.daemonOrigin);
  // literal loopback only. The sidecar forwards requests carrying identity
  // headers the daemon trusts, so pointing it at a non-loopback origin would
  // hand those to whatever answers.
  if (daemon.protocol !== "http:" && daemon.protocol !== "https:") {
    throw new Error("daemon origin must be http or https");
  }
  if (!isLoopbackHost(daemon.hostname)) {
    throw new Error("daemon origin must be a loopback host");
  }
  const doFetch = config.fetch ?? globalThis.fetch;
  const machineHeaders = new Headers();
  for (const [rawName, rawValue] of Object.entries(config.daemonHeaders ?? {})) {
    const name = rawName.toLowerCase();
    if (name !== "authorization" && name !== "x-team-machine-cloud-writer") {
      throw new Error("unsupported machine credential header");
    }
    if (
      typeof rawValue !== "string" ||
      rawValue.length === 0 ||
      rawValue.length > 4_096 ||
      !/^[\x20-\x7e]+$/.test(rawValue)
    ) {
      throw new Error("invalid machine credential header");
    }
    machineHeaders.set(name, rawValue);
  }
  const contexts = new GrantContextLimiter();

  /**
   * Handles one authorized HTTP request end to end: authorize, forward to the
   * daemon on loopback, and return the daemon's response framed for the device.
   */
  async function handle(request: Request): Promise<Response> {
    let authorization: CapabilityAuthorization;
    try {
      if (isUpgrade(request)) {
        // callers must use authorizeSocket and own the upgrade themselves.
        throw new Error("websocket upgrades are not handled by the request path");
      }
      authorization = await authorizeCapabilityRequest(config.authority, request);
    } catch (error) {
      return refuse(error, config.onRefused, request);
    }

    // resolved BEFORE the daemon call: looking it up afterwards means an
    // authorized POST could mutate the daemon and then fail to seal, returning
    // 403 and inviting a retry that mutates again.
    const secret = config.sharedSecret(authorization.deviceKeyFingerprint);
    if (!secret) {
      return refuse(
        new Error("no shared secret for the authorized device"),
        config.onRefused,
        request,
      );
    }
    let releaseContext: () => void;
    try {
      releaseContext = contexts.admit(
        authorization.grant.mac,
        "http",
        CAPABILITY_HTTP_CONTEXTS_PER_GRANT,
      );
    } catch (error) {
      return refuse(error, config.onRefused, request);
    }

    const url = new URL(request.url);
    const abort = new AbortController();
    const deadline = createDeadline(HTTP_RESPONSE_DEADLINE_MS, () => abort.abort());
    try {
      const daemonBody = openRequestBody(authorization, request, secret, config);
      const upstream = await doFetch(
        new Request(`${daemon.origin}${url.pathname}${url.search}`, {
          method: request.method,
          headers: daemonHeaders(authorization, daemonBody, machineHeaders),
          ...(request.method === "GET"
            ? {}
            : { body: daemonBody.slice().buffer as ArrayBuffer }),
          redirect: "manual",
          signal: abort.signal,
        }),
      );

      return sealResponse(upstream, authorization, secret, config, {
        abort,
        deadline,
        releaseContext,
      });
    } catch (error) {
      deadline.clear();
      releaseContext();
      return refuse(error, config.onRefused, request);
    }
  }

  /**
   * Authorizes a WebSocket upgrade and returns everything the Bun.serve
   * callback needs to run the relay itself.
   *
   * Throws on refusal, so there is no way to obtain a codec without having
   * authorized.
   */
  function authorizeSocket(request: Request): AuthorizedSocket {
    // an upgrade that is not an upgrade would otherwise get a socket codec
    // through the request path's blind spot.
    if (!isUpgrade(request)) throw new Error("not a websocket upgrade");
    const offered = (request.headers.get("sec-websocket-protocol") ?? "")
      .split(",")
      .map((value) => value.trim());
    if (!offered.includes(CAPABILITY_WS_PROTOCOL)) {
      throw new Error("websocket must offer the Team Machine subprotocol");
    }
    const authorization = authorizeCapabilityUpgrade(config.authority, request);
    const secret = config.sharedSecret(authorization.deviceKeyFingerprint);
    if (!secret) throw new Error("no shared secret for the authorized device");
    if (config.now() >= authorization.grant.expires_at_ms) {
      throw new Error("capability grant has expired");
    }
    const releaseContext = contexts.admit(
      authorization.grant.mac,
      "socket",
      CAPABILITY_SOCKET_CONTEXTS_PER_GRANT,
    );
    try {
      const context = requestContextV1({
        grant: authorization.grant,
        proof: authorization.proof,
        carrier: "ws:agentbus.v1",
      });
      const outbound = openCapabilityStream({
        grant: authorization.grant,
        streamID: socketDownStreamID(context),
        direction: "machine-to-device",
        sharedSecret: secret,
        randomBytes: config.randomBytes,
      });

    // the guard is per GRANT, from the registry, so a descriptor captured on an
    // earlier socket cannot be replayed onto a later one under the same live
    // grant. A per-socket guard would start empty every upgrade.
      const inboundGuard = config.streamGuards.forGrant(
        authorization.grant.mac,
        authorization.grant.expires_at_ms,
        config.now(),
      );
      let accepted = false;
      let released = false;
      const assertLive = () => {
        if (released) throw new Error("capability socket has closed");
        if (config.now() >= authorization.grant.expires_at_ms) {
          release();
          throw new Error("capability socket grant has expired");
        }
      };
      const release = () => {
        if (released) return;
        released = true;
        releaseContext();
      };

      return {
      authorization,
      responseProtocol: CAPABILITY_WS_PROTOCOL,
      descriptor: outbound.descriptor,
      encode: (chunk, options) => {
        assertLive();
        return encodeRecord(outbound.encoder.encode(chunk, options));
      },
      finishOutbound: () => {
        assertLive();
        return encodeRecord(outbound.encoder.encode(new Uint8Array(), { final: true }));
      },
      acceptInbound: (descriptorMessage) => {
        assertLive();
        if (accepted) throw new Error("inbound stream descriptor was already accepted");
        // spent BEFORE parsing. Marking it only on success let a caller present
        // a malformed descriptor, catch, and try another on the same socket,
        // which is a retry loop against the one-descriptor rule.
        accepted = true;
        const parsed = parseSocketStreamDescriptorMessage(descriptorMessage);
        if (parsed.direction !== "device-to-machine") {
          throw new Error("inbound descriptor must be device-to-machine");
        }
        // the expected id is computed locally from the verified proof. Taking
        // the relay's word for which stream this is would undo the binding.
        if (parsed.stream_id !== socketUpStreamID(context)) {
          throw new Error("inbound descriptor is not for this request context");
        }
        const decoder = inboundGuard.openDecoder({
          grant: authorization.grant,
          descriptor: parsed,
          sharedSecret: secret,
        });
        const records = new CapabilityRecordReader({
          now: config.now,
          completionDeadlineMs: 10_000,
        });
        return {
          push: (chunk) => {
            assertLive();
            return records.push(chunk).map((frame) => decoder.decode(frame));
          },
          finish: () => {
            records.finish();
            decoder.finish();
          },
          isClosed: () => decoder.isClosed,
          recordDeadlineAtMs: () => records.completionDeadlineAtMs,
        };
      },
      close: release,
      expiresAtMs: authorization.grant.expires_at_ms,
      peerDescriptorDeadlineMs: config.now() + SOCKET_DESCRIPTOR_DEADLINE_MS,
      idleTimeoutMs: config.idleTimeoutMs ?? SOCKET_IDLE_TIMEOUT_MS,
      };
    } catch (error) {
      releaseContext();
      throw error;
    }
  }

  return { handle, authorizeSocket };
}

function openRequestBody(
  authorization: CapabilityAuthorization,
  request: Request,
  secret: Uint8Array,
  config: CapabilityDataPlaneConfig,
): Uint8Array {
  const encodedDescriptor = request.headers.get(CAPABILITY_REQUEST_STREAM_HEADER);
  if (request.method === "GET") {
    if (encodedDescriptor !== null || authorization.body.byteLength !== 0) {
      throw new Error("capability GET request must not carry a request stream");
    }
    return new Uint8Array();
  }
  if (request.method !== "POST" || !encodedDescriptor) {
    throw new Error("capability POST request is missing its request stream");
  }
  const descriptor = decodeStreamDescriptorHeader(encodedDescriptor);
  if (
    descriptor.direction !== "device-to-machine" ||
    !/^http-request:[A-Za-z0-9_-]{16}$/.test(descriptor.stream_id)
  ) {
    throw new Error("capability request stream descriptor is invalid");
  }
  const decoder = config.streamGuards
    .forGrant(
      authorization.grant.mac,
      authorization.grant.expires_at_ms,
      config.now(),
    )
    .openDecoder({
      grant: authorization.grant,
      descriptor,
      sharedSecret: secret,
    });
  const records = new CapabilityRecordReader({
    now: config.now,
    completionDeadlineMs: 10_000,
  });
  const plaintext: Uint8Array[] = [];
  let plaintextLength = 0;
  let sawFinal = false;
  for (const frame of records.push(authorization.body)) {
    if (sawFinal) throw new Error("capability request continued after its final record");
    const decoded = decoder.decode(frame);
    plaintextLength += decoded.plaintext.byteLength;
    if (plaintextLength > CAPABILITY_REQUEST_MAX_PLAINTEXT_BYTES) {
      throw new Error("capability request plaintext is too large");
    }
    plaintext.push(decoded.plaintext);
    sawFinal = decoded.final;
  }
  records.finish();
  decoder.finish();
  if (!sawFinal) throw new Error("capability request stream is truncated");
  return concat(plaintext);
}

/**
 * Frames a daemon response for the device.
 *
 * The descriptor rides a response header and the body becomes stream frames, so
 * the relay between here and the phone sees ciphertext rather than diff or file
 * contents.
 */
function sealResponse(
  upstream: Response,
  authorization: CapabilityAuthorization,
  secret: Uint8Array,
  config: CapabilityDataPlaneConfig,
  lifecycle: {
    readonly abort: AbortController;
    readonly deadline: CapabilityDeadline;
    readonly releaseContext: () => void;
  },
): Promise<Response> {
  // per-PROOF, not per-grant. A shared id meant every concurrent request under
  // one grant used one key, so a relay could return response B as the answer to
  // request A and it would decrypt cleanly.
  const context = requestContextV1({
    grant: authorization.grant,
    proof: authorization.proof,
    carrier: "http",
  });
  const { descriptor, encoder } = openCapabilityStream({
    grant: authorization.grant,
    streamID: responseStreamID(context),
    direction: "machine-to-device",
    sharedSecret: secret,
    randomBytes: config.randomBytes,
  });

  // record 0 is the prelude, so status and metadata are INSIDE the cipher and
  // covered by the AEAD at sequence 0. An earlier version put the status in a
  // plaintext header, which a relay could rewrite while the body still
  // authenticated.
  const prelude: CapabilityResponsePreludeV1 = {
    version: 1,
    status: upstream.status,
    headers: Object.fromEntries(
      PRELUDE_HEADERS.flatMap((name) => {
        const value = upstream.headers.get(name);
        return value ? [[name, value]] : [];
      }),
    ),
  };

  validateCapabilityResponsePrelude(prelude);
  const preludeBytes = new TextEncoder().encode(JSON.stringify(prelude));
  const upstreamReader = upstream.body?.getReader();
  let remainder = new Uint8Array();
  let pending: Uint8Array | undefined;
  let bodyLength = 0n;
  let finished = false;
  let released = false;
  const expectedLength = authenticatedContentLength(prelude);
  const release = () => {
    if (released) return;
    released = true;
    lifecycle.deadline.clear();
    lifecycle.releaseContext();
  };
  const nextChunk = async (): Promise<Uint8Array | undefined> => {
    if (remainder.byteLength > 0) {
      const chunk = remainder.slice(0, CAPABILITY_STREAM_MAX_CHUNK_BYTES);
      remainder = remainder.slice(chunk.byteLength);
      return chunk;
    }
    if (!upstreamReader) return undefined;
    for (;;) {
      const { done, value } = await upstreamReader.read();
      if (done) return undefined;
      if (value.byteLength === 0) continue;
      const chunk = value.slice(0, CAPABILITY_STREAM_MAX_CHUNK_BYTES);
      remainder = value.slice(chunk.byteLength);
      return chunk;
    }
  };

  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      lifecycle.deadline.setHandler(() => {
        lifecycle.abort.abort();
        finished = true;
        release();
        controller.error(new Error("capability HTTP response deadline expired"));
      });
      controller.enqueue(encodeRecord(encoder.encode(preludeBytes, { final: false })));
    },
    async pull(controller) {
      if (finished) return;
      try {
        pending ??= await nextChunk();
        if (!pending) {
          if (expectedLength !== undefined && expectedLength !== bodyLength) {
            throw new Error("daemon response content length does not match its body");
          }
          controller.enqueue(encodeRecord(encoder.encode(new Uint8Array(), { final: true })));
          finished = true;
          controller.close();
          release();
          return;
        }

        const current = pending;
        const next = await nextChunk();
        bodyLength += BigInt(current.byteLength);
        if (expectedLength !== undefined && bodyLength > expectedLength) {
          throw new Error("daemon response exceeds its authenticated content length");
        }
        const isFinal = next === undefined;
        // the length is checked BEFORE the final record is emitted. Emitting
        // first and validating after means a short daemon body has already been
        // handed to the device inside an AUTHENTICATED final record, so the
        // device accepts a truncated response as complete. The sidecar would be
        // signing off on the truncation the final flag exists to prevent.
        if (isFinal && expectedLength !== undefined && expectedLength !== bodyLength) {
          throw new Error("daemon response content length does not match its body");
        }
        controller.enqueue(encodeRecord(encoder.encode(current, { final: isFinal })));
        pending = next;
        if (isFinal) {
          finished = true;
          controller.close();
          release();
        }
      } catch (error) {
        lifecycle.abort.abort();
        finished = true;
        release();
        controller.error(error);
      }
    },
    async cancel() {
      lifecycle.abort.abort();
      await upstreamReader?.cancel().catch(() => {});
      finished = true;
      release();
    },
  });

  const headers: Record<string, string> = {};
  // only the descriptor travels in the clear, and it is not secret. The
  // daemon's own headers describe plaintext this response no longer carries.
  headers["content-type"] = "application/octet-stream";
  headers[CAPABILITY_STREAM_HEADER] = encodeStreamDescriptorHeader(descriptor);
  if (expectedLength !== undefined) {
    const chunkSize = BigInt(CAPABILITY_STREAM_MAX_CHUNK_BYTES);
    const bodyRecordCount =
      expectedLength === 0n ? 1n : (expectedLength + chunkSize - 1n) / chunkSize;
    const wireLength =
      BigInt(preludeBytes.byteLength + CAPABILITY_RECORD_OVERHEAD_BYTES) +
      expectedLength +
      bodyRecordCount * BigInt(CAPABILITY_RECORD_OVERHEAD_BYTES);
    headers[CAPABILITY_RESPONSE_LENGTH_HEADER] = String(wireLength);
  }
  return Promise.resolve(new Response(body, { status: 200, headers }));
}

/**
 * Headers for the loopback hop, as an explicit allowlist.
 *
 * the proof covers method, path, query, content type, body and caller authority.
 * every other caller header is unauthenticated input. passing
 * them through hands the daemon Authorization, Cookie, Range and
 * X-Forwarded and X-Original-URL values that it may act on, and hop-by-hop
 * headers like Connection, Upgrade and Transfer-Encoding that change how the
 * loopback request is framed. Only what the daemon genuinely needs crosses.
 */
function daemonHeaders(
  authorization: CapabilityAuthorization,
  body: Uint8Array,
  machineHeaders: Headers,
): Headers {
  const headers = new Headers();
  if (authorization.proof.content_type) {
    headers.set("content-type", authorization.proof.content_type);
  }
  headers.set("content-length", String(body.byteLength));
  headers.set("accept-encoding", "identity");
  // synthesized, never copied: this namespace is how the sidecar tells the
  // daemon who it authorized, so anything a caller could inject into it would
  // assert an identity nobody verified.
  headers.set("x-team-machine-authorized-device", authorization.deviceKeyFingerprint);
  if (authorization.sessionID) headers.set("x-team-machine-authorized-session", authorization.sessionID);
  // opaque machine proof, never an asserted actor. the daemon verifies its
  // MAC, approved source, session, action, owner and expiry before using it.
  if (authorization.callerAuthority !== undefined) {
    headers.set(CAPABILITY_CONTENT_READER_HEADER, authorization.callerAuthority);
  }
  // These values come from the machine's local serve-info/token files, never
  // from the capability caller. Merge them only after rebuilding the caller
  // allowlist so tightening the daemon's loopback authentication cannot strand
  // the sidecar HTTP path.
  for (const [name, value] of machineHeaders) headers.set(name, value);
  return headers;
}

function isUpgrade(request: Request): boolean {
  return (request.headers.get("upgrade") ?? "").toLowerCase() === "websocket";
}

function isLoopbackHost(hostname: string): boolean {
  return hostname === "127.0.0.1" || hostname === "localhost" || hostname === "::1" || hostname === "[::1]";
}

/**
 * One shape for every refusal.
 *
 * The status and body are identical whatever failed, so the caller learns
 * nothing from them. This is NOT constant time: the checks it stands in for
 * (missing headers, unknown device, bad MAC, wrong scope, bad signature,
 * replay) exit at materially different stages, so a determined attacker can
 * still distinguish them by timing. Claiming otherwise would overstate it. The
 * detail goes to the machine-side sink, never to the caller.
 */
function refuse(
  error: unknown,
  onRefused?: (error: unknown, request?: Request) => void,
  request?: Request,
): Response {
  // a sink that throws must not change the response, or the uniform-refusal
  // property fails through the error path and becomes an oracle.
  try {
    onRefused?.(error, request);
  } catch {
    // deliberately swallowed; reporting is best-effort, refusing is not.
  }
  return new Response("forbidden", {
    status: 403,
    headers: {
      "content-type": "text/plain; charset=utf-8",
      "content-length": "9",
      // a refusal must never be cached, or an intermediary can serve it back
      // in place of a later legitimate response.
      "cache-control": "no-store",
      connection: "close",
    },
  });
}

export function encodeStreamDescriptorHeader(
  descriptor: CapabilityStreamDescriptorV1,
): string {
  const json = new TextEncoder().encode(JSON.stringify(descriptor));
  const encoded = encodeBytes(json);
  if (encoded.length > STREAM_DESCRIPTOR_HEADER_MAX_BYTES) {
    throw new Error("stream descriptor header is too large");
  }
  return encoded;
}

export function decodeStreamDescriptorHeader(value: string): CapabilityStreamDescriptorV1 {
  if (
    value.length === 0 ||
    value.length > STREAM_DESCRIPTOR_HEADER_MAX_BYTES ||
    !/^[A-Za-z0-9_-]+$/.test(value)
  ) {
    throw new Error("invalid stream descriptor header");
  }
  const padded = value.replace(/-/g, "+").replace(/_/g, "/");
  const binary = atob(padded + "=".repeat((4 - (padded.length % 4)) % 4));
  const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
  if (encodeBytes(bytes) !== value) throw new Error("stream descriptor header is not canonical");
  return parseCapabilityStreamDescriptor(
    parseStrictJSON(new TextDecoder("utf-8", { fatal: true }).decode(bytes)),
  );
}

export function parseCapabilityResponsePrelude(value: Uint8Array): CapabilityResponsePreludeV1 {
  if (value.byteLength === 0 || value.byteLength > 16 * 1024) {
    throw new Error("capability response prelude is outside its size limit");
  }
  const parsed = parseStrictJSON(new TextDecoder("utf-8", { fatal: true }).decode(value)) as unknown;
  return validateCapabilityResponsePrelude(parsed);
}

function validateCapabilityResponsePrelude(value: unknown): CapabilityResponsePreludeV1 {
  if (!isRecord(value) || !exactKeys(value, ["headers", "status", "version"])) {
    throw new Error("invalid capability response prelude");
  }
  if (
    value.version !== 1 ||
    !Number.isSafeInteger(value.status) ||
    Number(value.status) < 200 ||
    Number(value.status) > 599 ||
    !isRecord(value.headers)
  ) {
    throw new Error("invalid capability response prelude");
  }
  const headers: Record<string, string> = {};
  for (const [name, rawValue] of Object.entries(value.headers)) {
    if (!(PRELUDE_HEADERS as readonly string[]).includes(name)) {
      throw new Error("capability response prelude contains an unsupported header");
    }
    if (
      typeof rawValue !== "string" ||
      rawValue.length > 4_096 ||
      ![...rawValue].every((character) => {
        const code = character.charCodeAt(0);
        return code >= 0x20 && code <= 0x7e;
      })
    ) {
      throw new Error("capability response prelude contains an invalid header value");
    }
    if (name === "content-length" && !/^(0|[1-9][0-9]{0,15})$/.test(rawValue)) {
      throw new Error("capability response prelude contains an invalid content length");
    }
    if (name === "content-length" && BigInt(rawValue) > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new Error("capability response content length is too large");
    }
    headers[name] = rawValue;
  }
  return { version: 1, status: Number(value.status), headers };
}

function authenticatedContentLength(prelude: CapabilityResponsePreludeV1): bigint | undefined {
  const value = prelude.headers["content-length"];
  if (prelude.status === 204 || prelude.status === 304) {
    if (value !== undefined && value !== "0") {
      throw new Error("capability response status requires an empty body");
    }
    return 0n;
  }
  if (value !== undefined) return BigInt(value);
  return undefined;
}

function parseSocketStreamDescriptorMessage(value: string): CapabilityStreamDescriptorV1 {
  // V1 requires the descriptor to arrive as a TEXT WebSocket message. Accepting
  // a binary frame here blurs the split the protocol relies on: after the
  // handshake every binary message is a record, so a binary descriptor makes
  // "is this a record or a descriptor" ambiguous to the receiver.
  if (typeof value !== "string") {
    throw new Error("capability socket descriptor must be a text message");
  }
  const bytes = new TextEncoder().encode(value);
  if (bytes.byteLength === 0 || bytes.byteLength > SOCKET_DESCRIPTOR_MAX_BYTES) {
    throw new Error("capability socket descriptor is too large");
  }
  return parseCapabilityStreamDescriptor(
    parseStrictJSON(new TextDecoder("utf-8", { fatal: true }).decode(bytes)),
  );
}

function encodeBytes(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

type CapabilityDeadline = {
  readonly setHandler: (handler: () => void) => void;
  readonly clear: () => void;
};

function createDeadline(delayMs: number, initial: () => void): CapabilityDeadline {
  let handler = initial;
  let active = true;
  const timeout = setTimeout(() => {
    if (active) handler();
  }, delayMs);
  return {
    setHandler(next) {
      handler = next;
    },
    clear() {
      active = false;
      clearTimeout(timeout);
    },
  };
}

class GrantContextLimiter {
  private readonly counts = new Map<string, number>();

  admit(grantMac: string, kind: "http" | "socket", capacity: number): () => void {
    const key = `${grantMac}:${kind}`;
    const count = this.counts.get(key) ?? 0;
    if (count >= capacity) throw new Error(`capability ${kind} contexts are at capacity`);
    this.counts.set(key, count + 1);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const current = this.counts.get(key);
      if (current === undefined || current <= 1) this.counts.delete(key);
      else this.counts.set(key, current - 1);
    };
  }
}

function exactKeys(value: Record<string, unknown>, expected: readonly string[]): boolean {
  const actual = Object.keys(value).sort();
  const sortedExpected = [...expected].sort();
  return (
    actual.length === sortedExpected.length &&
    actual.every((key, index) => key === sortedExpected[index])
  );
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}


export type { CapabilityGrantV1 };

import {
  createCapabilityProof,
  type CapabilityGrantV1,
  type CapabilityMethod,
  type CapabilityProofV1,
} from "./capabilityGrant";
import {
  CAPABILITY_CONTENT_READER_HEADER,
  CAPABILITY_GRANT_HEADER,
  CAPABILITY_PROOF_HEADER,
  encodeCapabilityHeaders,
  type CapabilityAuthorization,
} from "./capabilityMiddleware";
import type { PinnedMachineKey } from "./capabilityRoute";

/**
 * Just the authorize half of a machine authority.
 *
 * Structural rather than the concrete CapabilityAuthorizer so a caller can pass
 * `Pick<MachineCapabilityAuthority, "authorize">` and this file never depends
 * on where minting lives.
 */
export type CapabilityAuthorizing = {
  authorize(options: {
    readonly headers: { get(name: string): string | null | undefined };
    readonly method: CapabilityMethod;
    readonly path: string;
    readonly query?: string;
    readonly contentType?: string;
    readonly body: Uint8Array;
  }): CapabilityAuthorization;
};

// The wire that carries capability-authorized requests between a device and the
// owning machine's tunnel. Two transports, because WebSocket cannot carry the
// headers HTTP can.
//
// HTTP: grant and proof ride request headers.
//
// WebSocket: browser and React Native `WebSocket` expose no way to set request
// headers, so they ride `Sec-WebSocket-Protocol`, which the client CAN set.
// The plan allowed "subprotocol/query"; this uses subprotocol ONLY. A query
// string is written to proxy and server access logs as a matter of course, and
// keeping credentials and content out of logs is the entire point of this lane.
// A capability in a URL would be logged at the tunnel and anywhere else the
// request passes.
//
// PROVISIONING INVARIANT, and it is not visible from this code: the proof binds
// the EXACT `URL.search` string with no normalization, so anything that rewrites
// a query in transit breaks legitimate requests. On the machine's data hostname
// that means Cloudflare's "Normalize URLs to origin" must stay Off (its
// default), and no Worker or Transform Rule may rewrite the query. With
// normalization on, RFC 3986 canonicalization decodes percent-encoded unreserved
// bytes and uppercases escapes, and correct proofs start failing closed. Exact
// binding is the right trade: the alternative is normalizing here and hoping our
// canonical form matches every intermediary's, which fails open rather than
// shut.

const WS_GRANT_PREFIX = "agentbus-capability.";
const WS_PROOF_PREFIX = "agentbus-proof.";
/**
 * The subprotocol a server echoes to accept the socket.
 *
 * A server must NOT echo the grant-bearing value: the response header is
 * visible to every intermediary and lands in client-side logs and devtools,
 * doubling the exposure of a credential that only ever needed to travel one
 * way. The client offers this stable token alongside the capability, and the
 * server selects it.
 */
export const CAPABILITY_WS_PROTOCOL = "agentbus.v1";

/** Builds the headers for one capability-authorized HTTP request. */
export function capabilityRequestHeaders(options: {
  readonly grant: CapabilityGrantV1;
  readonly devicePrivateKey: Uint8Array;
  readonly machineKey: PinnedMachineKey;
  readonly method: CapabilityMethod;
  readonly path: string;
  /** Query string with its leading "?", or "" when absent. Bound into the proof. */
  readonly query?: string;
  /**
   * Request content type. Bound into the proof AND emitted as the header, so
   * the value the daemon sees is the value that was signed.
   */
  readonly contentType?: string;
  readonly callerAuthority?: string;
  readonly body: Uint8Array;
  readonly issuedAtMs: number;
  readonly randomBytes: (length: number) => Uint8Array;
}): { readonly headers: Record<string, string>; readonly proof: CapabilityProofV1 } {
  // the proof comes back because the device must derive its request context
  // from it to know which stream key the response will use. Returning only
  // headers made that derivation impossible on the client side.
  const proof = createCapabilityProof(options);
  const headers = encodeCapabilityHeaders(options.grant, proof);
  // emitted here rather than left to the caller: a caller that signed one
  // content type and sent another would fail verification with no clue why,
  // and one that signed it and sent nothing would authorize as empty.
  if (proof.content_type) headers["content-type"] = proof.content_type;
  if (options.callerAuthority !== undefined) {
    headers[CAPABILITY_CONTENT_READER_HEADER] = options.callerAuthority;
  }
  return { headers, proof };
}

/**
 * Builds the `Sec-WebSocket-Protocol` values for a capability-authorized socket.
 *
 * The proof binds method `WS`, the request path, and an empty body, so a
 * capability minted for one session's terminal cannot open another's.
 */
export function capabilityWebSocketProtocols(options: {
  readonly grant: CapabilityGrantV1;
  readonly devicePrivateKey: Uint8Array;
  readonly machineKey: PinnedMachineKey;
  readonly path: string;
  /** Query string with its leading "?", or "" when absent. Bound into the proof. */
  readonly query?: string;
  readonly issuedAtMs: number;
  readonly randomBytes: (length: number) => Uint8Array;
}): { readonly protocols: readonly string[]; readonly proof: CapabilityProofV1 } {
  const proof = createCapabilityProof({ ...options, method: "WS", body: new Uint8Array() });
  const encoded = encodeCapabilityHeaders(options.grant, proof);
  return {
    protocols: [
      CAPABILITY_WS_PROTOCOL,
      `${WS_GRANT_PREFIX}${encoded[CAPABILITY_GRANT_HEADER]}`,
      `${WS_PROOF_PREFIX}${encoded[CAPABILITY_PROOF_HEADER]}`,
    ],
    proof,
  };
}

/**
 * Machine side, HTTP. Reads the body ONCE and authorizes those exact bytes.
 *
 * Handlers must use the returned `body` and must not read the request again.
 * A second read is either empty, because the stream is consumed, or a different
 * buffer, and either way it is not what the possession proof covered.
 */
/**
 * Cap on bodies being read before any of them is authorized.
 *
 * The context limiter runs only AFTER a body is fully read, so it cannot bound
 * this window: arbitrarily many slow senders can each be holding up to the body
 * cap while none has been authorized yet. This is the gate for that window.
 */
export const CAPABILITY_PREAUTH_CONCURRENCY = 16;
let preauthInFlight = 0;

export async function authorizeCapabilityRequest(
  authorizer: CapabilityAuthorizing,
  request: Request,
  /** A test may tighten this, but no caller can lengthen the protocol ceiling. */
  options?: { readonly preauthDeadlineMs?: number },
): Promise<CapabilityAuthorization> {
  assertNoMethodOverride(request.headers);
  const method = httpMethod(request.method);
  const url = new URL(request.url);
  if (preauthInFlight >= CAPABILITY_PREAUTH_CONCURRENCY) {
    throw new Error("too many unauthorized requests in flight");
  }
  preauthInFlight += 1;
  let body: Uint8Array;
  try {
    body = await readBoundedBody(request, boundedPreauthDeadline(options?.preauthDeadlineMs));
  } finally {
    // released as soon as the body is read, authorized or not: the slot exists
    // to bound the unauthenticated read window, not the whole request.
    preauthInFlight -= 1;
  }
  return authorizer.authorize({
    headers: request.headers,
    method,
    path: url.pathname,
    query: url.search,
    // the ACTUAL header, so a relay that rewrites it fails verification. An
    // unbound content type let a relay change how the daemon interprets a body
    // the device had already signed; defaulting to empty here would leave that
    // hole open while looking bound.
    contentType: request.headers.get("content-type") ?? "",
    body,
  });
}

/**
 * Ceiling on an unauthenticated request body.
 *
 * The body must be read before it can be authorized, since the proof binds its
 * hash, so this is bytes an unauthenticated caller can make the machine buffer.
 * Enforced while reading rather than from Content-Length, which is a client
 * claim. Fixed rather than per-call: an overridable bound is one NaN or
 * Infinity away from no bound at all, and bulk data on this plane travels as
 * responses and WS frames, not request bodies.
 */
export const CAPABILITY_MAX_BODY_BYTES = 12 * 1024 * 1024;

/**
 * Deadline for reading a body that has not been authorized yet.
 *
 * The body must be buffered before the proof can be checked, so this is time an
 * UNAUTHENTICATED caller can hold a slot. A size cap alone does not bound it: a
 * sender dribbling one byte at a time stays under every byte limit forever.
 */
export const CAPABILITY_PREAUTH_BODY_DEADLINE_MS = 10_000;

async function readBoundedBody(
  request: Request,
  deadlineMs: number = CAPABILITY_PREAUTH_BODY_DEADLINE_MS,
  now: () => number = Date.now,
): Promise<Uint8Array> {
  const stream = request.body;
  if (!stream) return new Uint8Array();
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  // absolute, from the first read. Progress does not extend it, or a slow
  // sender could hold the slot indefinitely while always making progress.
  const deadline = now() + deadlineMs;
  // the deadline must RACE the read, not sit between reads. Checking between
  // them cannot interrupt a read that never resolves, so a sender that opens a
  // body and then goes silent held the slot forever.
  let expire: ReturnType<typeof setTimeout> | undefined;
  const expired = new Promise<never>((_resolve, reject) => {
    expire = setTimeout(
      () => reject(new Error("request body exceeded the preauthorization deadline")),
      Math.max(0, deadline - now()),
    );
  });
  try {
    for (;;) {
      const { done, value } = await Promise.race([reader.read(), expired]);
      if (done) break;
      total += value.byteLength;
      // checked per chunk, so an oversized or lying body is abandoned mid-read
      // rather than after it has all been buffered.
      if (total > CAPABILITY_MAX_BODY_BYTES) {
        // cancel, not just release: releasing stops this consumer but leaves
        // the underlying request source producing.
        await reader.cancel();
        throw new Error("request body exceeds the capability body limit");
      }
      chunks.push(value);
    }
    reader.releaseLock();
  } catch (error) {
    // cancel on ANY exit, including the deadline, or the underlying source
    // keeps producing into a reader nobody is draining.
    await reader.cancel().catch(() => undefined);
    reader.releaseLock();
    throw error;
  } finally {
    // success, size refusal, read error and expiry all clear the scheduled
    // callback immediately. Leaving it alive retains the request/reader until
    // the full deadline and can fire after the operation already failed.
    if (expire !== undefined) clearTimeout(expire);
  }
  const body = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    body.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return body;
}

function boundedPreauthDeadline(value: number | undefined): number {
  if (value === undefined) return CAPABILITY_PREAUTH_BODY_DEADLINE_MS;
  if (!Number.isSafeInteger(value) || value < 1) {
    throw new Error("invalid capability preauthorization deadline");
  }
  return Math.min(value, CAPABILITY_PREAUTH_BODY_DEADLINE_MS);
}

/**
 * Machine side, WebSocket upgrade. Pulls the capability out of the requested
 * subprotocols rather than headers.
 */
export function authorizeCapabilityUpgrade(
  authorizer: CapabilityAuthorizing,
  request: Request,
): CapabilityAuthorization {
  assertNoMethodOverride(request.headers);
  const offered = (request.headers.get("sec-websocket-protocol") ?? "")
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  // exactly three values, no more: ignoring extras lets a relay append its own
  // offers, and a duplicate stable token is an ambiguity the server would
  // otherwise resolve silently.
  if (offered.length !== 3) {
    throw new Error("websocket must offer exactly the three Team Machine values");
  }
  if (offered.filter((value) => value === CAPABILITY_WS_PROTOCOL).length !== 1) {
    throw new Error("websocket must offer the stable Team Machine protocol exactly once");
  }
  const grant = single(offered, WS_GRANT_PREFIX);
  const proof = single(offered, WS_PROOF_PREFIX);
  const url = new URL(request.url);

  return authorizer.authorize({
    // adapted to the same header interface, so the WS path runs through the
    // identical validation and crypto as HTTP rather than a parallel copy.
    headers: {
      get: (name: string) =>
        name === CAPABILITY_GRANT_HEADER ? grant : name === CAPABILITY_PROOF_HEADER ? proof : null,
    },
    method: "WS",
    path: url.pathname,
    query: url.search,
    body: new Uint8Array(),
  });
}

/**
 * The subprotocol to echo when accepting the socket: the stable token, never
 * the grant-bearing value. See CAPABILITY_WS_PROTOCOL.
 */
export function capabilityUpgradeResponseProtocol(request: Request): string | undefined {
  const offered = (request.headers.get("sec-websocket-protocol") ?? "")
    .split(",")
    .map((value) => value.trim());
  return offered.includes(CAPABILITY_WS_PROTOCOL) ? CAPABILITY_WS_PROTOCOL : undefined;
}

function single(offered: readonly string[], prefix: string): string {
  const matches = offered.filter((value) => value.startsWith(prefix));
  // exactly one: two capabilities on one socket is ambiguous about which was
  // authorized, and picking either silently is how the wrong one gets used.
  if (matches.length !== 1) throw new Error("websocket must offer exactly one capability value");
  return matches[0].slice(prefix.length);
}

/**
 * Method-override headers are a rewrite of request semantics that the proof
 * never covered: a correctly signed POST carrying `X-HTTP-Method-Override:
 * DELETE` authorizes as POST here, and a proxy or framework downstream may then
 * act on DELETE. Checking `request.method` alone does not close that, because
 * the override lives in a header no one authenticated. Refuse the request
 * rather than strip the header, since stripping only helps consumers that see
 * this exact Request object.
 */
function assertNoMethodOverride(headers: { get(name: string): string | null | undefined }): void {
  for (const header of ["x-http-method-override", "x-method-override", "x-http-method"]) {
    if (headers.get(header)) throw new Error("method override headers are not accepted");
  }
}

function httpMethod(method: string): CapabilityMethod {
  // HTTP method tokens are case-sensitive, so uppercasing would accept "get"
  // as GET when it is simply a different, unknown method.
  if (method === "GET" || method === "POST") return method;
  // deliberately not mapped: HEAD would authorize as GET while bypassing the
  // body binding, and anything else has no capability scope meaning.
  throw new Error("method is not carried by the capability data plane");
}

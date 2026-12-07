import { env as workerBindings } from "cloudflare:workers";
import {
  createSyncDurableObject,
  createSyncWorker,
  type SyncHostEnv,
} from "limesync/cloudflare/sync";
import type { NormalizedClaims } from "limesync";
import { createSyncQueries } from "limesync/data/server";

import { queries } from "limesync:app/server";
import { MACHINE_WRITER_FLEET_QUERY_NAMES } from "../../../features/tm/data/machineWriterFleetQueries";
import { createTeamMachineCloudEdgeMutators } from "./edge-mutators";
import { AgentbusEnrollmentDurableObject, CLOUD_CLAIMS_HEADER } from "./enrollment-registry";
import {
  AgentbusBrowserAuthDurableObject,
  BROWSER_SESSION_COOKIE,
  type BrowserSessionClaims,
} from "./browser-auth";
import {
  CLOUD_TASK_WRITE_PAUSE_TABLE,
  TEAM_MACHINE_CLOUD_SCHEMA_ID,
  initializeTeamMachineCloudSchema,
  rotateCloudTablesAside,
  teamMachineCloudEdgeSchema,
  teamMachineCloudManifestHash,
} from "./schema";
import { mintCloudWakeToken, verifyCloudWakeToken } from "./wake-token";
import { teamMachineZeroSchema } from "../../../features/tm/zeroSchema";
import {
  inspectCloudSpendBudget,
  resetCloudSpendOverride,
  setCloudSpendOverride,
} from "./spend-guard";
import { serveWebRelease } from "../web-release";
import { browserEnrollmentLifecycleRouteAllowed, exactSameOrigin, formatBrowserSessionCookie } from "./browser-auth-contract";
import { decodeBrowserBootstrapMaterial } from "../../../features/tm/cloud/browserBootstrapContract";
import { verifySignedFleetMembership } from "../../../features/tm/cloud/fleetRegistry";

import { serveCommandBody, normalizeCommandPush, commandStorageFormat, CommandBodyStorageError, storeCommandBody, loadStoredCommandBody } from "./command-bodies";
import { readCommandBody } from "../../../features/tm/cloud/commandBodies";
import { parseCloudCommandEnvelope } from "../../../features/tm/cloud/controlProtocol";

type BetaRole = "machine-writer" | "device" | "approver";

type BetaTokenRecord = {
  token: string;
  networkID: string;
  deviceID: string;
  role: BetaRole;
  sourceID?: string;
  codecID?: string;
};

type BetaClaims = NormalizedClaims &
  Omit<BetaTokenRecord, "token" | "role"> & {
    role: BetaRole | "admin";
    keyFingerprint?: string;
    enrollmentRequestID?: string;
  };

interface Env extends SyncHostEnv {
  SYNC_DO: DurableObjectNamespace;
  ENROLLMENT_DO: DurableObjectNamespace;
  BROWSER_AUTH_DO: DurableObjectNamespace;
  WEB_RELEASES?: R2Bucket;
  COMMAND_BODIES?: R2Bucket;
  CLOUD_COMMAND_STORAGE_FORMAT: "inline" | "reference";
  TM_BETA_TOKENS: string;
  ADMIN_KEY?: string;
  WAKE_KEY?: string;
}

// the commit this bundle was built from, substituted at bundle time by
// cloud:deploy's --define (wrangler.cloud.toml holds the "unrecorded" default
// for dev and dry runs). a binding would not do: a deploy that changes only a
// binding may reuse running isolates, so a warm network object can report
// the previous commit while the stateless Worker advances. in the bundle, a new
// commit is new code, and an object can only run the source it reports.
declare const CLOUD_WORKER_SOURCE_SHA: string;

const MACHINE_WRITER_AUTHORIZED_QUERY_NAMES = new Set<string>(
  MACHINE_WRITER_FLEET_QUERY_NAMES,
);

const syncQueries = createSyncQueries({
  schema: teamMachineZeroSchema,
  queries,
  mapClaims(claims) {
    const beta = claims as BetaClaims;
    return {
      id: beta.userID,
      role: beta.role,
      deviceID: beta.deviceID,
      ...(beta.sourceID ? { sourceID: beta.sourceID } : {}),
    };
  },
  validateQuery({ authData, queryName, params }) {
    if (!authData) throw new Error("cloud query requires authenticated claims");
    if (authData.role === "admin") return;
    if (authData.role === "machine-writer") {
      if (MACHINE_WRITER_AUTHORIZED_QUERY_NAMES.has(queryName)) return;
      if (
        queryName === "cloudCommand.cloudCommandByDevice" &&
        params &&
        typeof params === "object" &&
        !Array.isArray(params) &&
        (params as { requesting_device_id?: unknown }).requesting_device_id ===
          authData.sourceID
      ) {
        return
      }
      if (
        queryName !== "cloudCommand.pendingCloudCommandsByMachine" ||
        !params ||
        typeof params !== "object" ||
        Array.isArray(params) ||
        (params as { machine_id?: unknown }).machine_id !== authData.sourceID
      ) {
        throw new Error("machine writer query is outside its machine scope");
      }
      return;
    }
    if (authData.role === "device" || authData.role === "approver") {
      if (queryName !== "cloudCommand.cloudCommandByDevice") return;
      if (
        !params ||
        typeof params !== "object" ||
        Array.isArray(params) ||
        (params as { requesting_device_id?: unknown }).requesting_device_id !==
          authData.deviceID
      ) {
        throw new Error("cloud command query is outside its device scope");
      }
      return;
    }
    throw new Error("cloud query role is not authorized");
  },
});

const config = {
  hostVersion: "agentbus-cloud-beta-v1",
  schema: teamMachineCloudEdgeSchema as unknown as typeof teamMachineZeroSchema,
  mutators: createTeamMachineCloudEdgeMutators({
    storageFormat: () => commandStorageFormat((workerBindings as Env).CLOUD_COMMAND_STORAGE_FORMAT),
    async storeCommandBody(envelope) {
      const bucket = (workerBindings as Env).COMMAND_BODIES;
      if (!bucket) throw new CommandBodyStorageError("command body storage unavailable");
      return storeCommandBody(bucket, "command", envelope);
    },
    async readCommandBody(reference) {
      const bucket = (workerBindings as Env).COMMAND_BODIES;
      if (!bucket) throw new CommandBodyStorageError("command body storage unavailable");
      return parseCloudCommandEnvelope(await loadStoredCommandBody(bucket, "command", reference));
    },
  }),
  initialize: initializeTeamMachineCloudSchema,
  authenticate: authenticateBetaToken,
  authorize(_request: Request, claims: BetaClaims, namespace: string) {
    return claims.networkID === namespace;
  },
  queries: syncQueries,
  // retire persisted unbounded fleet task queries when an existing client returns.
  queryTransformVersion: 1,
  authorizeWake(request: Request, env: Env) {
    const networkID = networkFromRequest(request);
    return networkID !== null && verifyCloudWakeToken({
      token: new URL(request.url).searchParams.get("wakeToken"),
      secret: env.WAKE_KEY,
      networkID,
    });
  },
  authorizeNotify: () => false,
  async authorizeAdmin(request: Request, env: Env) {
    const presented = request.headers.get("x-admin-key");
    if (!env.ADMIN_KEY || !presented) return false;
    return secretEqual(presented, env.ADMIN_KEY);
  },
  namespace: networkFromRequest,
  retainChanges: 16_384,
} as const;

const syncWorker = createSyncWorker<Env, typeof teamMachineZeroSchema>(config);

const SyncDurableObjectBase =
  createSyncDurableObject<Env, typeof teamMachineZeroSchema>(config);

export class AgentbusSyncDurableObject extends SyncDurableObjectBase {
  readonly #storage: DurableObjectStorage;
  readonly #env: Env;

  constructor(ctx: DurableObjectState, env: Env) {
    // the host initializes inside its own constructor, so the rename that must
    // not run under the host's whole-database cell scan happens first.
    ctx.storage.transactionSync(() =>
      rotateCloudTablesAside({
        exec: (query, params = []) => ctx.storage.sql.exec(query, ...params) as never,
        query: (query, params = []) =>
          ctx.storage.sql.exec(query, ...params).toArray() as never,
      }),
    );
    super(ctx, env);
    this.#storage = ctx.storage;
    this.#env = env;
  }

  async fetch(request: Request): Promise<Response> {
    // this generation also runs cloud.applyBatch. the stateless Worker may
    // already have advanced while an existing network object still runs old code.
    // sourceSHA names the commit cloud:deploy built this generation from, so
    // the daemon deploy gate refuses a daemon whose Worker-affecting source
    // the live Worker does not have yet. unrecorded is an unstamped build:
    // local dev and dry runs.
    if (isCloudManifestRoute(new URL(request.url).pathname)) {
      if (request.method !== "GET") {
        return Response.json({ error: "method not allowed" }, { status: 405 });
      }
      return Response.json(
        {
          version: 1,
          schemaID: TEAM_MACHINE_CLOUD_SCHEMA_ID,
          manifestHash: await teamMachineCloudManifestHash(),
          sourceSHA: CLOUD_WORKER_SOURCE_SHA,
          commandStorageFormat: commandStorageFormat(this.#env.CLOUD_COMMAND_STORAGE_FORMAT),
        },
        { headers: { "cache-control": "no-store" } },
      );
    }
    const operatorRoute = cloudOperatorRoute(new URL(request.url).pathname);
    if (operatorRoute) {
      return operatorRoute === "spend"
        ? spendControlResponse(request, this.#storage)
        : taskWriteControlResponse(request, this.#storage);
    }
    const baseFetch = (SyncDurableObjectBase.prototype as {
      fetch?: (request: Request) => Response | Promise<Response>;
    }).fetch;
    if (!baseFetch) {
      return Response.json({ error: "sync durable object has no fetch handler" }, { status: 500 });
    }
    return baseFetch.call(this, request);
  }
}
export { AgentbusEnrollmentDurableObject };
export { AgentbusBrowserAuthDurableObject };

export default {
  async fetch(request, env, ctx): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/health") {
      return Response.json({ ok: true, service: "agentbus-cloud-beta" });
    }
    const browserAuth = await browserAuthResponse(request, env);
    if (browserAuth) return browserAuth;

    const webRelease = await serveWebRelease(request, env);
    if (webRelease) return webRelease;

    const networkID = networkFromRequest(request);
    if (!networkID) return Response.json({ error: "invalid network namespace" }, { status: 404 });
    // public metadata only, with the same namespace routing as mutations.
    if (isCloudManifestRoute(url.pathname)) {
      return env.SYNC_DO.get(env.SYNC_DO.idFromName(networkID)).fetch(request);
    }
    if (cloudOperatorRoute(url.pathname)) {
      const claims = await authenticateBetaToken(request, env);
      if (!claims) return Response.json({ error: "missing authentication" }, { status: 401 });
      if (claims.networkID !== networkID || claims.role !== "approver") {
        return Response.json({ error: "operator credential required" }, { status: 403 });
      }
      const headers = new Headers();
      const contentType = request.headers.get("content-type");
      if (contentType) headers.set("content-type", contentType);
      headers.set("x-team-machine-network-operator", claims.deviceID);
      return env.SYNC_DO.get(env.SYNC_DO.idFromName(networkID)).fetch(request.url, {
        method: request.method,
        headers,
        body: request.body,
      });
    }
    if (isWakeTokenRoute(url.pathname)) {
      if (request.method !== "POST") {
        return Response.json({ error: "method not allowed" }, { status: 405 });
      }
      const claims = await authenticateBetaToken(request, env);
      if (!claims) return Response.json({ error: "missing authentication" }, { status: 401 });
      if (claims.networkID !== networkID) {
        return Response.json({ error: "credential network mismatch" }, { status: 403 });
      }
      if (!env.WAKE_KEY) {
        return Response.json({ error: "wake capability signing is unavailable" }, { status: 503 });
      }
      return Response.json({
        token: await mintCloudWakeToken({
          secret: env.WAKE_KEY,
          networkID,
          deviceID: claims.deviceID,
        }),
      });
    }
    if (isEnrollmentRoute(url.pathname)) {
      const sanitizedHeaders = new Headers(request.headers);
      sanitizedHeaders.delete(CLOUD_CLAIMS_HEADER);
      sanitizedHeaders.delete("x-agentbus-cloud-claims");
      const sanitizedRequest = new Request(request, { headers: sanitizedHeaders });
      const browserCookie = cookieValue(sanitizedRequest.headers.get("cookie"), BROWSER_SESSION_COOKIE);
      const claims = browserCookie
        ? await authenticateBrowserSession(sanitizedRequest, env, "enrollment")
        : await authenticateBetaToken(sanitizedRequest, env);
      if (!claims) return Response.json({ error: "missing authentication" }, { status: 401 });
      if (claims.networkID !== networkID) {
        return Response.json({ error: "credential network mismatch" }, { status: 403 });
      }
      sanitizedHeaders.set(CLOUD_CLAIMS_HEADER, encodeURIComponent(JSON.stringify(claims)));
      const response = await env.ENROLLMENT_DO.get(env.ENROLLMENT_DO.idFromName(networkID)).fetch(sanitizedRequest.url, {
        method: sanitizedRequest.method,
        headers: sanitizedHeaders,
        body: sanitizedRequest.body,
      });
      if (browserCookie && sanitizedRequest.method === "POST" && !sanitizedRequest.url.split("/enrollments/")[1]) {
        if (!response.ok) return response;
        const result = await response.clone().json() as { enrollment_request_id?: string; recipient?: { key_fingerprint?: string } };
        if (!result.enrollment_request_id || result.recipient?.key_fingerprint !== claims.keyFingerprint) {
          return Response.json({ error: "enrollment binding did not match browser key" }, { status: 409 });
        }
        const binding = await browserAuthDO(env, claims.networkID).fetch(new Request("https://browser-auth.internal/bind", {
          method: "POST",
          headers: { "content-type": "application/json", "x-tm-session": browserCookie },
          body: JSON.stringify({ enrollment_request_id: result.enrollment_request_id, key_fingerprint: claims.keyFingerprint }),
        }));
        if (!binding.ok) return Response.json({ error: "browser session binding was rejected" }, { status: 409 });
      }
      return response;
    }

    if (url.pathname.startsWith(`/${networkID}/command-bodies/`)) {
      // bearer clients may have a different web origin. cookie writes still
      // require the existing same-origin browser-session authentication.
      const cors = {
        "access-control-allow-origin": "*",
        "access-control-allow-methods": "GET, PUT, OPTIONS",
        "access-control-allow-headers": "authorization, content-type",
      };
      if (request.method === "OPTIONS") return new Response(null, { status: 204, headers: cors });
      const claims = await authenticateBetaToken(request, env);
      const response = claims
        ? await serveCommandBody(request, env.COMMAND_BODIES, claims, networkID)
        : Response.json({ error: "missing authentication" }, { status: 401 });
      const headers = new Headers(response.headers);
      for (const [key, value] of Object.entries(cors)) headers.set(key, value);
      return new Response(response.body, { status: response.status, headers });
    }
    if (url.pathname === `/${networkID}/push` && request.method === "POST") {
      const claims = await authenticateBetaToken(request, env);
      if (!claims) return Response.json({ error: "missing authentication" }, { status: 401 });
      if (claims.networkID !== networkID) return Response.json({ error: "credential network mismatch" }, { status: 403 });
      let bytes: Uint8Array;
      try {
        // retain the existing HTTP admission bound for every other mutation too.
        bytes = await readCommandBody(request.body, 1_048_576);
      } catch {
        return Response.json({ error: "request body exceeded 1048576 bytes" }, { status: 413 });
      }
      let push;
      try {
        push = JSON.parse(new TextDecoder().decode(bytes));
        await normalizeCommandPush(push, claims, env.COMMAND_BODIES, commandStorageFormat(env.CLOUD_COMMAND_STORAGE_FORMAT));
      } catch (error) {
        return Response.json({ error: error instanceof Error ? error.message : "invalid command reference" }, { status: error instanceof CommandBodyStorageError ? 503 : 400 });
      }
      // normalization changes bytes, never mutation identity or ordering.
      bytes = new TextEncoder().encode(JSON.stringify(push));
      if (bytes.byteLength > 1_048_576) return Response.json({ error: "request body exceeded 1048576 bytes" }, { status: 413 });
      // the constructor preserves incoming request metadata; the DOM/Bun
      // constructor overload loses Cloudflare's read-only cf type.
      const forwarded = new Request(request, { headers: withoutContentLength(request.headers), body: bytes.buffer as ArrayBuffer }) as typeof request;
      return syncWorker.fetch!(forwarded, env, ctx);
    }
    return syncWorker.fetch!(request, env, ctx);
  },
} satisfies ExportedHandler<Env>;

function withoutContentLength(input: Headers) {
  const headers = new Headers(input);
  headers.delete("content-length");
  return headers;
}

async function authenticateBetaToken(request: Request, env: Env): Promise<BetaClaims | null> {
  const authorization = request.headers.get("authorization");
  if (!authorization?.startsWith("Bearer ")) {
    return authenticateBrowserSession(request, env);
  }
  const presented = authorization.slice("Bearer ".length);
  if (!presented) return null;
  const records = parseTokenRecords(env.TM_BETA_TOKENS);
  for (const record of records) {
    if (!(await secretEqual(presented, record.token))) continue;
    return {
      userID: record.deviceID,
      networkID: record.networkID,
      deviceID: record.deviceID,
      role: record.role,
      ...(record.sourceID ? { sourceID: record.sourceID } : {}),
      ...(record.codecID ? { codecID: record.codecID } : {}),
    };
  }
  return null;
}

type BrowserAuthMode = "active" | "enrollment" | "session";

async function authenticateBrowserSession(request: Request, env: Env, mode: BrowserAuthMode = "active"): Promise<BetaClaims | null> {
  const token = cookieValue(request.headers.get("cookie"), BROWSER_SESSION_COOKIE);
  if (!token) return null;
  if (isCookieStateChanging(request) && !sameOriginRequest(request)) return null;
  const networkID = scopedTokenNetwork(token);
  if (!networkID) return null;
  const response = await browserAuthDO(env, networkID).fetch(new Request("https://browser-auth.internal/validate", {
    method: "POST",
    headers: { "x-tm-session": token },
  }));
  if (!response.ok) return null;
  const claims = (await response.json()) as BrowserSessionClaims;
  if (claims.role !== "device" || claims.networkID !== networkID || !validNetworkID(claims.networkID) || !claims.deviceID || !claims.keyFingerprint) return null;
  if (mode === "session") return claims;
  if (!claims.enrollmentRequestID) return mode === "enrollment" && isEnrollmentCreateRoute(request) ? claims : null;
  const status = await browserEnrollmentStatus(claims, env);
  if (status.state === "active" && status.recipient_device_id === claims.deviceID && status.recipient?.key_fingerprint === claims.keyFingerprint) return claims;
  if (mode === "enrollment" && status.state === "pending" && isBoundEnrollmentLifecycleRoute(request, claims.enrollmentRequestID, claims.keyFingerprint, status)) return claims;
  return null;
}

async function browserAuthResponse(request: Request, env: Env): Promise<Response | null> {
  const url = new URL(request.url);
  if (!url.pathname.startsWith("/auth/browser/")) return null;
  if (url.pathname === "/auth/browser/bootstrap") {
    if (request.method !== "POST") return Response.json({ error: "method not allowed" }, { status: 405 });
    const claims = await authenticateBearerOnly(request, env);
    if (!claims || claims.role !== "device") return Response.json({ error: "device bearer required" }, { status: 401 });
    const body = await boundedBrowserJSON(request, ["network_id", "bootstrap_secret"], 256 * 1024);
    if (body.network_id !== claims.networkID) return Response.json({ error: "network mismatch" }, { status: 403 });
    let material;
    try {
      if (typeof body.bootstrap_secret !== "string") throw new Error("invalid browser bootstrap secret");
      material = decodeBrowserBootstrapMaterial(body.bootstrap_secret);
      if (material.network_id !== claims.networkID) throw new Error("browser bootstrap network mismatch");
      verifySignedFleetMembership(material.signed_approval, material.anchor.cloud.adminIdentityPublicKey);
    } catch {
      return Response.json({ error: "invalid browser bootstrap trust material" }, { status: 400 });
    }
    const admin = material.signed_approval.snapshot.machines.find(
      (machine) => machine.encryption_key.machine_id === material.anchor.machineEncryptionKey.machine_id,
    );
    if (
      material.anchor.cloud.deviceID !== claims.deviceID ||
      material.anchor.cloud.networkID !== claims.networkID ||
      material.signed_approval.snapshot.admin_machine_id !== material.anchor.machineEncryptionKey.machine_id ||
      !admin ||
      admin.state !== "active" ||
      admin.encryption_key.key_fingerprint !== material.anchor.machineEncryptionKey.key_fingerprint
    ) return Response.json({ error: "browser bootstrap issuer is not the pinned active device" }, { status: 403 });
    const response = await browserAuthDO(env, claims.networkID).fetch(new Request("https://browser-auth.internal/issue", {
      method: "POST",
      headers: { "content-type": "application/json", "cf-connecting-ip": request.headers.get("cf-connecting-ip") ?? "unknown" },
      body: JSON.stringify({
        network_id: claims.networkID,
        issued_by_device_id: claims.deviceID,
        anchor_device_id: material.anchor.cloud.deviceID,
        bootstrap_secret: body.bootstrap_secret,
      }),
    }));
    return response;
  }
  if (url.pathname === "/auth/browser/exchange") {
    if (request.method !== "POST") return Response.json({ error: "method not allowed" }, { status: 405 });
    if (!sameOriginRequest(request)) return Response.json({ error: "same-origin request required" }, { status: 403 });
    const body = await boundedBrowserJSON(request, ["bootstrap_secret", "device_id", "key_fingerprint"]);
    const networkID = scopedTokenNetwork(String(body.bootstrap_secret));
    if (!networkID) return Response.json({ error: "invalid bootstrap secret" }, { status: 401 });
    const response = await browserAuthDO(env, networkID).fetch(new Request("https://browser-auth.internal/exchange", {
      method: "POST",
      headers: { "content-type": "application/json", "cf-connecting-ip": request.headers.get("cf-connecting-ip") ?? "unknown" },
      body: JSON.stringify(body),
    }));
    if (!response.ok) return response;
    const result = (await response.json()) as { version: 1; session_token: string; network_id: string; device_id: string };
    const headers = new Headers({ "cache-control": "no-store", "content-type": "application/json" });
    headers.append("set-cookie", browserSessionCookie(result.session_token));
    return new Response(JSON.stringify({ version: 1, network_id: result.network_id, device_id: result.device_id }), { status: 200, headers });
  }
  if (url.pathname === "/auth/browser/session") {
    if (request.method !== "GET") return Response.json({ error: "method not allowed" }, { status: 405 });
    const claims = await authenticateBrowserSession(request, env, "session");
    if (!claims) return Response.json({ authenticated: false }, { status: 401, headers: { "cache-control": "no-store" } });
    const status = await browserEnrollmentStatus(claims, env);
    const active = status.state === "active" && status.recipient_device_id === claims.deviceID && status.recipient?.key_fingerprint === claims.keyFingerprint;
    const enrollmentState = claims.enrollmentRequestID ? status.state ?? "revoked" : "unbound";
    if (claims.enrollmentRequestID && !active && enrollmentState !== "pending") {
      return Response.json({
        authenticated: false,
        session_authenticated: false,
        enrollment_active: false,
        enrollment_request_id: claims.enrollmentRequestID,
        enrollment_state: enrollmentState,
        network_id: claims.networkID,
        device_id: claims.deviceID,
      }, {
        status: 401,
        headers: {
          "cache-control": "no-store",
          "set-cookie": browserSessionCookie("", 0),
        },
      });
    }
    return Response.json({
      authenticated: active,
      session_authenticated: true,
      enrollment_active: active,
      enrollment_request_id: claims.enrollmentRequestID,
      // A bound request that can no longer be read is not an active session
      // target. Report it as revoked/unavailable rather than making a stale
      // cookie look enrolled to the browser.
      enrollment_state: enrollmentState,
      network_id: claims.networkID,
      device_id: claims.deviceID,
    }, { headers: { "cache-control": "no-store" } });
  }
  if (url.pathname === "/auth/browser/logout") {
    if (request.method !== "POST") return Response.json({ error: "method not allowed" }, { status: 405 });
    const token = cookieValue(request.headers.get("cookie"), BROWSER_SESSION_COOKIE);
    if (!sameOriginRequest(request)) return Response.json({ error: "same-origin request required" }, { status: 403 });
    if (token) {
      const networkID = scopedTokenNetwork(token);
      if (networkID) await browserAuthDO(env, networkID).fetch(new Request("https://browser-auth.internal/logout", { method: "POST", headers: { "x-tm-session": token } }));
    }
    return new Response(null, { status: 204, headers: { "set-cookie": browserSessionCookie("", 0), "cache-control": "no-store" } });
  }
  return Response.json({ error: "not found" }, { status: 404 });
}

async function authenticateBearerOnly(request: Request, env: Env): Promise<BetaClaims | null> {
  const authorization = request.headers.get("authorization");
  if (!authorization?.startsWith("Bearer ")) return null;
  // Do not clone the caller's body into the auth-only request. Cloudflare's
  // Request constructor consumes a streamed body, which would make the actual
  // bootstrap JSON unreadable by boundedBrowserJSON below.
  return authenticateBetaToken(new Request(request.url, { headers: new Headers({ authorization }) }), env);
}

function browserAuthDO(env: Env, networkID: string) {
  return env.BROWSER_AUTH_DO.get(env.BROWSER_AUTH_DO.idFromName(`browser-auth:${networkID}`));
}

export function browserSessionCookie(token: string, maxAge = Math.floor(8 * 60 * 60)): string {
  return formatBrowserSessionCookie(BROWSER_SESSION_COOKIE, token, maxAge);
}

export function sameOriginRequest(request: Request): boolean {
  const origin = request.headers.get("origin");
  return exactSameOrigin(origin, new URL(request.url).origin);
}

function isCookieStateChanging(request: Request): boolean {
  return !["GET", "HEAD", "OPTIONS"].includes(request.method);
}

function scopedTokenNetwork(token: string): string | null {
  const networkID = token.split(".", 1)[0];
  return networkID && validNetworkID(networkID) ? networkID : null;
}

type BrowserEnrollmentClaims = {
  readonly networkID: string;
  readonly deviceID: string;
  readonly keyFingerprint?: string;
  readonly enrollmentRequestID?: string;
};

async function browserEnrollmentIsActive(claims: BrowserEnrollmentClaims, env: Env): Promise<boolean> {
  if (!claims.enrollmentRequestID) return false;
  const status = await browserEnrollmentStatus(claims, env);
  return status.state === "active" && status.recipient_device_id === claims.deviceID && status.recipient?.key_fingerprint === claims.keyFingerprint;
}

type BrowserEnrollmentStatus = { state?: string; recipient_device_id?: string; recipient?: { key_fingerprint?: string } };

async function browserEnrollmentStatus(claims: BrowserEnrollmentClaims, env: Env): Promise<BrowserEnrollmentStatus> {
  if (!claims.enrollmentRequestID) return {};
  const response = await env.ENROLLMENT_DO.get(env.ENROLLMENT_DO.idFromName(claims.networkID)).fetch(
    `https://enrollment.internal/${claims.networkID}/encryption/enrollments/${encodeURIComponent(claims.enrollmentRequestID)}`,
    { headers: { [CLOUD_CLAIMS_HEADER]: encodeURIComponent(JSON.stringify(claims)) } },
  );
  if (!response.ok) return {};
  return await response.json() as BrowserEnrollmentStatus;
}

function isEnrollmentCreateRoute(request: Request): boolean {
  const parts = new URL(request.url).pathname.split("/").filter(Boolean);
  return request.method === "POST" && parts.length === 3 && parts[1] === "encryption" && parts[2] === "enrollments";
}

function isBoundEnrollmentLifecycleRoute(
  request: Request,
  requestID: string,
  keyFingerprint: string | undefined,
  status: BrowserEnrollmentStatus,
): boolean {
  return browserEnrollmentLifecycleRouteAllowed({
    method: request.method,
    pathname: new URL(request.url).pathname,
    requestID,
    keyFingerprint,
    recipientKeyFingerprint: status.recipient?.key_fingerprint,
  });
}

async function boundedBrowserJSON(request: Request, keys: readonly string[], maxBytes = 8 * 1024) {
  const bytes = new Uint8Array(await request.arrayBuffer());
  if (bytes.byteLength > maxBytes) throw new Error("browser auth request is too large");
  let value: unknown;
  try { value = JSON.parse(new TextDecoder().decode(bytes)); } catch { throw new Error("browser auth request is not valid JSON"); }
  if (!isRecord(value) || Object.keys(value).length !== keys.length || keys.some((key) => !(key in value))) throw new Error("browser auth request has unexpected fields");
  return value;
}

function cookieValue(header: string | null, name: string): string | null {
  for (const part of header?.split(";") ?? []) {
    const [key, ...value] = part.trim().split("=");
    if (key === name) return value.join("=") || null;
  }
  return null;
}

function parseTokenRecords(value: string | undefined): BetaTokenRecord[] {
  if (!value) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(value);
  } catch {
    return [];
  }
  if (!Array.isArray(parsed)) return [];
  return parsed.flatMap((candidate) => {
    if (
      !isRecord(candidate) ||
      typeof candidate.token !== "string" ||
      candidate.token.length < 32 ||
      typeof candidate.networkID !== "string" ||
      !validNetworkID(candidate.networkID) ||
      typeof candidate.deviceID !== "string" ||
      !candidate.deviceID ||
      !["machine-writer", "device", "approver"].includes(String(candidate.role))
    ) {
      return [];
    }
    if (
      candidate.role === "machine-writer" &&
      (typeof candidate.sourceID !== "string" ||
        !candidate.sourceID ||
        typeof candidate.codecID !== "string" ||
        !candidate.codecID)
    ) {
      return [];
    }
    return [candidate as BetaTokenRecord];
  });
}

function networkFromRequest(request: Request) {
  const [networkID] = new URL(request.url).pathname.split("/").filter(Boolean);
  return networkID && validNetworkID(networkID) ? networkID : null;
}

function isEnrollmentRoute(pathname: string) {
  const [, area, collection] = pathname.split("/").filter(Boolean);
  return area === "encryption" && collection === "enrollments";
}

function isWakeTokenRoute(pathname: string) {
  const [, area] = pathname.split("/").filter(Boolean);
  return area === "wake-token";
}

function isCloudManifestRoute(pathname: string) {
  const parts = pathname.split("/").filter(Boolean);
  return parts.length === 2 && parts[1] === "cloud-manifest";
}

function cloudOperatorRoute(pathname: string) {
  const [, area, ...rest] = pathname.split("/").filter(Boolean);
  return rest.length === 0 && (area === "spend" || area === "task-writes") ? area : undefined;
}

async function taskWriteControlResponse(request: Request, storage: DurableObjectStorage) {
  const networkID = networkFromRequest(request);
  if (!networkID || !request.headers.get("x-team-machine-network-operator")) {
    return Response.json({ error: "missing operator context" }, { status: 403 });
  }
  try {
    let requested: boolean | undefined;
    if (request.method === "PUT") {
      const body = await boundedJson(request, 16 * 1024);
      exactKeys(body, ["confirmNetworkID", "paused"]);
      if (body.confirmNetworkID !== networkID || typeof body.paused !== "boolean") {
        throw new TypeError("confirmNetworkID and paused must identify the requested task write state");
      }
      requested = body.paused;
    } else if (request.method !== "GET") {
      return Response.json({ error: "method not allowed" }, { status: 405 });
    }
    const paused = storage.transactionSync(() => {
      if (requested === true) {
        storage.sql.exec(`INSERT OR IGNORE INTO ${CLOUD_TASK_WRITE_PAUSE_TABLE} (id) VALUES (1)`);
      } else if (requested === false) {
        storage.sql.exec(`DELETE FROM ${CLOUD_TASK_WRITE_PAUSE_TABLE} WHERE id = 1`);
      }
      return storage.sql.exec(`SELECT id FROM ${CLOUD_TASK_WRITE_PAUSE_TABLE} WHERE id = 1`)
        .toArray().length > 0;
    });
    return Response.json({ networkID, paused }, { headers: { "cache-control": "no-store" } });
  } catch (error) {
    return Response.json(
      { error: error instanceof Error ? error.message : "invalid cloud task write control request" },
      { status: error instanceof TypeError ? 400 : 500 },
    );
  }
}

async function spendControlResponse(request: Request, storage: DurableObjectStorage) {
  const networkID = networkFromRequest(request);
  const updatedBy = request.headers.get("x-team-machine-network-operator");
  if (!networkID || !updatedBy) {
    return Response.json({ error: "missing operator context" }, { status: 403 });
  }
  const sql = {
    async exec(query: string, params: readonly unknown[] = []) {
      const cursor = storage.sql.exec(query, ...params);
      return { changes: cursor.rowsWritten };
    },
    async query<Row extends Record<string, unknown>>(
      query: string,
      params: readonly unknown[] = [],
    ) {
      return storage.sql.exec<Row & Record<string, SqlStorageValue>>(query, ...params).toArray();
    },
  };
  try {
    if (request.method === "GET") {
      return Response.json({ networkID, status: await inspectCloudSpendBudget(sql) });
    }
    const body = await boundedJson(request, 16 * 1024);
    if (body.confirmNetworkID !== networkID) {
      return Response.json(
        { error: "confirmNetworkID must match the target network" },
        { status: 400 },
      );
    }
    if (request.method === "PUT") {
      exactKeys(body, ["confirmNetworkID", "windowUnits", "dayUnits"]);
      const previous = await inspectCloudSpendBudget(sql);
      await setCloudSpendOverride(sql, {
        windowUnits: body.windowUnits as number,
        dayUnits: body.dayUnits as number,
        updatedAtMs: Date.now(),
        updatedBy,
      });
      return Response.json({ networkID, previous, status: await inspectCloudSpendBudget(sql) });
    }
    if (request.method === "DELETE") {
      exactKeys(body, ["confirmNetworkID"]);
      const previous = await inspectCloudSpendBudget(sql);
      await resetCloudSpendOverride(sql);
      return Response.json({ networkID, previous, status: await inspectCloudSpendBudget(sql) });
    }
    return Response.json({ error: "method not allowed" }, { status: 405 });
  } catch (error) {
    return Response.json(
      { error: error instanceof Error ? error.message : "invalid spend control request" },
      { status: error instanceof TypeError ? 400 : 500 },
    );
  }
}

async function boundedJson(request: Request, maxBytes: number) {
  const bytes = new Uint8Array(await request.arrayBuffer());
  if (bytes.byteLength > maxBytes) throw new TypeError("operator request is too large");
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder().decode(bytes));
  } catch {
    throw new TypeError("operator request is not valid JSON");
  }
  if (!isRecord(value)) throw new TypeError("operator request must be an object");
  return value;
}

function exactKeys(value: Record<string, unknown>, expected: readonly string[]) {
  if (Object.keys(value).length !== expected.length || expected.some((key) => !(key in value))) {
    throw new TypeError("operator request has unexpected fields");
  }
}

function validNetworkID(value: string) {
  return /^[A-Za-z0-9_-]{1,128}$/.test(value);
}

async function secretEqual(left: string, right: string) {
  const encoder = new TextEncoder();
  const [leftDigest, rightDigest] = await Promise.all([
    crypto.subtle.digest("SHA-256", encoder.encode(left)),
    crypto.subtle.digest("SHA-256", encoder.encode(right)),
  ]);
  const leftBytes = new Uint8Array(leftDigest);
  const rightBytes = new Uint8Array(rightDigest);
  let difference = 0;
  for (let index = 0; index < leftBytes.length; index++) {
    difference |= leftBytes[index] ^ rightBytes[index];
  }
  return difference === 0;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

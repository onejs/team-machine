// supporter fulfillment: the app posts its StoreKit 2 Transaction.jwsRepresentation
// and every route verifies it statelessly against the pinned Apple root.

export const SUPPORTER_BUNDLE_ID = "dev.tamagui.agentbus";
export const SUPPORTER_PRODUCT_ID = "dev.tamagui.agentbus.supporter.annual";

// https://www.apple.com/certificateauthority/AppleRootCA-G3.cer
// sha-256 63:34:3A:BF:B8:9A:6A:03:EB:B5:7E:9B:3F:5F:A7:BE:7C:4F:5C:75:6F:30:17:B3:A8:C4:88:C3:65:3E:91:79
export const APPLE_ROOT_CA_G3 =
  "MIICQzCCAcmgAwIBAgIILcX8iNLFS5UwCgYIKoZIzj0EAwMwZzEbMBkGA1UEAwwSQXBwbGUgUm9vdCBDQSAtIEczMSYwJAYDVQQLDB1BcHBsZSBDZXJ0aWZpY2F0aW9uIEF1dGhvcml0eTETMBEGA1UECgwKQXBwbGUgSW5jLjELMAkGA1UEBhMCVVMwHhcNMTQwNDMwMTgxOTA2WhcNMzkwNDMwMTgxOTA2WjBnMRswGQYDVQQDDBJBcHBsZSBSb290IENBIC0gRzMxJjAkBgNVBAsMHUFwcGxlIENlcnRpZmljYXRpb24gQXV0aG9yaXR5MRMwEQYDVQQKDApBcHBsZSBJbmMuMQswCQYDVQQGEwJVUzB2MBAGByqGSM49AgEGBSuBBAAiA2IABJjpLz1AcqTtkyJygRMc3RCV8cWjTnHcFBbZDuWmBSp3ZHtfTjjTuxxEtX/1H7YyYl3J6YRbTzBPEVoA/VhYDKX1DyxNB0cTddqXl5dvMVztK517IDvYuVTZXpmkOlEKMaNCMEAwHQYDVR0OBBYEFLuw3qFYM4iapIqZ3r6966/ayySrMA8GA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgEGMAoGCCqGSM49BAMDA2gAMGUCMQCD6cHEFl4aXTQY2e3v9GwOAEZLuN+yRhHFD/3meoyhpmvOwgPUnPWTxnS4at+qIxUCMG1mihDK1A3UT82NQz60imOlM27jbdoXt2QfyFMm+YhidDkLF1vLUagM6BgD56KyKA==";

// apple's own verifiers require these marker extensions, so a leaf from another
// apple-issued chain (apple pay, wallet) cannot sign a transaction.
const APPLE_LEAF_MARKER = "1.2.840.113635.100.6.11.1";
const APPLE_INTERMEDIATE_MARKER = "1.2.840.113635.100.6.2.1";

const MAX_REQUEST_BYTES = 64 * 1024;
const BUG_REPORT_KEYS = ["jws", "title", "body", "diagnostics"] as const;

type Bytes = Uint8Array<ArrayBuffer>;

export type SupporterEnv = {
  SUPPORTER_ISSUE_REPO?: string;
  SUPPORTER_ISSUES_GITHUB_TOKEN?: string;
  SUPPORTER_STOREKIT_TESTING?: string;
  SUPPORTER_XCODE_ROOT_CERT?: string;
};

export type SupporterOptions = {
  appleRoot?: string;
  fetch?: typeof fetch;
  now?: () => number;
};

export type SupporterTransaction = {
  originalTransactionId: string;
  transactionId: string;
  environment: "Production" | "Sandbox" | "Xcode";
  expiresDate: number;
};

class SupporterError extends Error {
  constructor(readonly status: number, message: string) {
    super(message);
  }
}

export async function supporterResponse(
  request: Request,
  env: SupporterEnv,
  options: SupporterOptions = {},
): Promise<Response | null> {
  const url = new URL(request.url);
  if (!url.pathname.startsWith("/supporter/")) return null;
  try {
    if (url.pathname !== "/supporter/bug-report") throw new SupporterError(404, "unknown supporter route");
    if (request.method !== "POST") throw new SupporterError(405, "method not allowed");
    const input = await readBody(request, BUG_REPORT_KEYS);
    const transaction = await verifySupporterTransaction(input.jws, {
      appleRoot: options.appleRoot ?? APPLE_ROOT_CA_G3,
      testing: env.SUPPORTER_STOREKIT_TESTING === "true",
      xcodeRoot: env.SUPPORTER_XCODE_ROOT_CERT,
      now: (options.now ?? Date.now)(),
    });
    return Response.json(await fileBugReport(input, transaction, env, options.fetch ?? fetch), {
      headers: { "cache-control": "no-store" },
    });
  } catch (error) {
    if (!(error instanceof SupporterError)) throw error;
    return Response.json({ error: error.message }, { status: error.status, headers: { "cache-control": "no-store" } });
  }
}

async function fileBugReport(
  input: Record<string, unknown>,
  transaction: SupporterTransaction,
  env: SupporterEnv,
  github: typeof fetch,
): Promise<{ issueUrl: string }> {
  const title = boundedString(input.title, "title", 1, 200);
  const body = boundedString(input.body, "body", 0, 20_000);
  const diagnostics = input.diagnostics;
  if (!isRecord(diagnostics) || !hasExactKeys(diagnostics, ["app", "os", "daemon"])) {
    throw new SupporterError(400, "diagnostics must contain exactly app, os and daemon");
  }
  const app = boundedString(diagnostics.app, "diagnostics.app", 0, 100);
  const os = boundedString(diagnostics.os, "diagnostics.os", 0, 100);
  const daemon = boundedString(diagnostics.daemon, "diagnostics.daemon", 0, 100);
  const repo = requiredRepo(env.SUPPORTER_ISSUE_REPO);
  const token = required(env.SUPPORTER_ISSUES_GITHUB_TOKEN);
  // a stable pseudonym groups one supporter's reports without publishing
  // their apple transaction id.
  const supporter = hex(await sha256(transaction.originalTransactionId)).slice(0, 12);
  const response = await github(`https://api.github.com/repos/${repo}/issues`, {
    method: "POST",
    headers: githubHeaders(token),
    body: JSON.stringify({
      title,
      labels: ["priority-supporter"],
      body: [
        body,
        "",
        "---",
        `App: ${inlineCode(app)}`,
        `OS: ${inlineCode(os)}`,
        `Daemon: ${inlineCode(daemon)}`,
        `Supporter: \`${supporter}\` (${transaction.environment})`,
      ].join("\n"),
    }),
  });
  if (response.status !== 201) throw new SupporterError(502, `GitHub issue creation failed with ${response.status}`);
  const issue = (await response.json()) as { html_url?: unknown };
  if (typeof issue.html_url !== "string") throw new SupporterError(502, "GitHub returned no issue URL");
  return { issueUrl: issue.html_url };
}

/**
 * Verifies an App Store signed transaction: the x5c chain ends in a pinned
 * root, each certificate is signed by the next and currently valid, the
 * payload is signed by the leaf, and the transaction is an active Supporter
 * subscription. Sandbox and Xcode transactions pass only with testing on;
 * Xcode's local StoreKit certificate is its own anchor.
 */
export async function verifySupporterTransaction(
  jws: unknown,
  options: { appleRoot: string; testing: boolean; xcodeRoot?: string; now: number },
): Promise<SupporterTransaction> {
  if (typeof jws !== "string" || jws.length > 32 * 1024) throw new SupporterError(400, "jws must be a string");
  const parts = jws.split(".");
  if (parts.length !== 3) throw new SupporterError(400, "jws is malformed");
  const header = decodeJSON(parts[0]);
  const payload = decodeJSON(parts[1]);
  const signature = fromBase64(parts[2], true);
  if (!header || !payload || !signature) throw new SupporterError(400, "jws is malformed");
  if (header.alg !== "ES256" || !Array.isArray(header.x5c) || header.x5c.length < 1 || header.x5c.length > 4) {
    throw new SupporterError(400, "jws header must be ES256 with an x5c chain");
  }
  const chainDer = header.x5c.flatMap((entry) => (typeof entry === "string" ? (fromBase64(entry, false) ?? []) : []));
  if (chainDer.length !== header.x5c.length) throw new SupporterError(400, "jws x5c is malformed");
  const environment = payload.environment;
  const xcode = environment === "Xcode";
  if (environment !== "Production" && !(options.testing && (environment === "Sandbox" || xcode))) {
    throw new SupporterError(403, `transaction environment ${String(environment)} is not accepted`);
  }
  const anchor = xcode ? options.xcodeRoot : options.appleRoot;
  if (!anchor) throw new SupporterError(403, "no trust anchor is configured for Xcode transactions");

  const chain = chainDer.map(parseCertificate);
  if (!bytesEqual(chainDer[chainDer.length - 1], fromBase64(anchor, false) ?? new Uint8Array(0))) {
    throw new SupporterError(401, "jws chain does not end in the pinned root");
  }
  if (!xcode) {
    if (chain.length !== 3) throw new SupporterError(401, "apple chain must have three certificates");
    if (!chain[0].extensions.has(APPLE_LEAF_MARKER) || !chain[1].extensions.has(APPLE_INTERMEDIATE_MARKER) || !chain[1].ca) {
      throw new SupporterError(401, "jws chain is not an App Store signing chain");
    }
  }
  for (let index = 0; index < chain.length; index++) {
    const certificate = chain[index];
    if (options.now < certificate.notBefore || options.now > certificate.notAfter) {
      throw new SupporterError(401, "jws chain certificate is outside its validity");
    }
    if (index + 1 < chain.length && !(await verifyCertificateSignature(certificate, chain[index + 1]))) {
      throw new SupporterError(401, "jws chain signature is invalid");
    }
  }
  const leafKey = await importEcKey(chain[0], "P-256");
  const signed = new TextEncoder().encode(`${parts[0]}.${parts[1]}`);
  if (!(await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, leafKey, signature, signed))) {
    throw new SupporterError(401, "jws signature is invalid");
  }

  if (payload.bundleId !== SUPPORTER_BUNDLE_ID) throw new SupporterError(403, "transaction is for another app");
  if (payload.productId !== SUPPORTER_PRODUCT_ID) throw new SupporterError(403, "transaction is for another product");
  if (payload.revocationDate !== undefined) throw new SupporterError(403, "transaction was revoked");
  if (typeof payload.expiresDate !== "number" || payload.expiresDate <= options.now) {
    throw new SupporterError(403, "subscription has expired");
  }
  const originalTransactionId = payload.originalTransactionId;
  const transactionId = payload.transactionId;
  if (typeof originalTransactionId !== "string" || !/^[0-9]{1,32}$/.test(originalTransactionId) || typeof transactionId !== "string") {
    throw new SupporterError(400, "transaction ids are malformed");
  }
  return { originalTransactionId, transactionId, environment, expiresDate: payload.expiresDate };
}

type Certificate = {
  tbs: Bytes;
  signatureHash: "SHA-256" | "SHA-384";
  signature: Bytes;
  spki: Bytes;
  curve: "P-256" | "P-384";
  notBefore: number;
  notAfter: number;
  extensions: Set<string>;
  ca: boolean;
};

const SIGNATURE_HASHES: Record<string, Certificate["signatureHash"]> = {
  "1.2.840.10045.4.3.2": "SHA-256",
  "1.2.840.10045.4.3.3": "SHA-384",
};
const CURVES: Record<string, Certificate["curve"]> = {
  "1.2.840.10045.3.1.7": "P-256",
  "1.3.132.0.34": "P-384",
};

function parseCertificate(der: Bytes): Certificate {
  try {
    const [tbsNode, algorithmNode, signatureNode] = children(der, readNode(der, 0, 0x30));
    const tbs = der.subarray(tbsNode.offset, tbsNode.end);
    let fields = children(der, tbsNode);
    if (fields[0].tag === 0xa0) fields = fields.slice(1);
    const [, , , validityNode, , spkiNode, ...optional] = fields;
    const [notBefore, notAfter] = children(der, validityNode).map((node) => parseTime(der, node));
    const [spkiAlgorithm] = children(der, spkiNode);
    const [keyType, curveNode] = children(der, spkiAlgorithm);
    if (oid(der, keyType) !== "1.2.840.10045.2.1") throw new Error("not an EC key");
    const curve = CURVES[oid(der, curveNode)];
    const signatureHash = SIGNATURE_HASHES[oid(der, children(der, algorithmNode)[0])];
    if (!curve || !signatureHash || signatureNode.tag !== 0x03) throw new Error("unsupported algorithm");
    const extensions = new Set<string>();
    let ca = false;
    const extensionsNode = optional.find((node) => node.tag === 0xa3);
    if (extensionsNode) {
      for (const extension of children(der, children(der, extensionsNode)[0])) {
        const parts = children(der, extension);
        const id = oid(der, parts[0]);
        extensions.add(id);
        if (id === "2.5.29.19") {
          const value = parts[parts.length - 1];
          const constraints = children(der, readNode(der, value.start, 0x30));
          ca = constraints[0]?.tag === 0x01 && der[constraints[0].start] !== 0;
        }
      }
    }
    return {
      tbs,
      signatureHash,
      signature: der.subarray(signatureNode.start + 1, signatureNode.end),
      spki: der.subarray(spkiNode.offset, spkiNode.end),
      curve,
      notBefore,
      notAfter,
      extensions,
      ca,
    };
  } catch {
    throw new SupporterError(400, "jws x5c certificate is malformed");
  }
}

async function verifyCertificateSignature(certificate: Certificate, issuer: Certificate) {
  const size = issuer.curve === "P-256" ? 32 : 48;
  const raw = ecdsaDerToRaw(certificate.signature, size);
  if (!raw) return false;
  const key = await importEcKey(issuer, issuer.curve);
  return crypto.subtle.verify({ name: "ECDSA", hash: certificate.signatureHash }, key, raw, certificate.tbs);
}

async function importEcKey(certificate: Certificate, curve: Certificate["curve"]) {
  if (certificate.curve !== curve) throw new SupporterError(401, "jws signing key has the wrong curve");
  return crypto.subtle.importKey("spki", certificate.spki, { name: "ECDSA", namedCurve: curve }, false, ["verify"]);
}

function ecdsaDerToRaw(der: Bytes, size: number): Bytes | null {
  try {
    const sequence = readNode(der, 0, 0x30);
    const [r, s] = children(der, sequence);
    const raw = new Uint8Array(size * 2);
    for (const [index, node] of [r, s].entries()) {
      let value = der.subarray(node.start, node.end);
      while (value.length > size && value[0] === 0) value = value.subarray(1);
      if (value.length > size) return null;
      raw.set(value, size * (index + 1) - value.length);
    }
    return raw;
  } catch {
    return null;
  }
}

type Node = { tag: number; offset: number; start: number; end: number };

function readNode(der: Bytes, offset: number, expectedTag?: number): Node {
  const tag = der[offset];
  if (tag === undefined || (expectedTag !== undefined && tag !== expectedTag)) throw new Error("unexpected DER tag");
  let length = der[offset + 1];
  let start = offset + 2;
  if (length & 0x80) {
    const count = length & 0x7f;
    if (count < 1 || count > 3) throw new Error("unsupported DER length");
    length = 0;
    for (let index = 0; index < count; index++) length = (length << 8) | der[start + index];
    start += count;
  }
  const end = start + length;
  if (end > der.length) throw new Error("truncated DER");
  return { tag, offset, start, end };
}

function children(der: Bytes, parent: Node): Node[] {
  const nodes: Node[] = [];
  for (let offset = parent.start; offset < parent.end; ) {
    const node = readNode(der, offset);
    nodes.push(node);
    offset = node.end;
  }
  return nodes;
}

function oid(der: Bytes, node: Node): string {
  if (node.tag !== 0x06) throw new Error("expected OID");
  const bytes = der.subarray(node.start, node.end);
  const parts = [Math.floor(bytes[0] / 40), bytes[0] % 40];
  let value = 0;
  for (const byte of bytes.subarray(1)) {
    value = value * 128 + (byte & 0x7f);
    if (!(byte & 0x80)) {
      parts.push(value);
      value = 0;
    }
  }
  return parts.join(".");
}

function parseTime(der: Bytes, node: Node): number {
  const text = new TextDecoder().decode(der.subarray(node.start, node.end));
  const match = node.tag === 0x17
    ? /^(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})Z$/.exec(text)
    : node.tag === 0x18
      ? /^(\d{4})(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})Z$/.exec(text)
      : null;
  if (!match) throw new Error("unsupported certificate time");
  let year = Number(match[1]);
  if (node.tag === 0x17) year += year < 50 ? 2000 : 1900;
  return Date.UTC(year, Number(match[2]) - 1, Number(match[3]), Number(match[4]), Number(match[5]), Number(match[6]));
}

async function readBody(request: Request, keys: readonly string[]): Promise<Record<string, unknown>> {
  const bytes = new Uint8Array(await request.arrayBuffer());
  if (bytes.byteLength > MAX_REQUEST_BYTES) throw new SupporterError(413, "request is too large");
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder().decode(bytes));
  } catch {
    throw new SupporterError(400, "request is not valid JSON");
  }
  if (!isRecord(value) || !hasExactKeys(value, keys)) {
    throw new SupporterError(400, `request must contain exactly ${keys.join(", ")}`);
  }
  return value;
}

function decodeJSON(segment: string): Record<string, unknown> | null {
  const bytes = fromBase64(segment, true);
  return bytes && jsonRecord(new TextDecoder().decode(bytes));
}

function jsonRecord(text: string): Record<string, unknown> | null {
  try {
    const value = JSON.parse(text);
    return isRecord(value) ? value : null;
  } catch {
    return null;
  }
}

function fromBase64(value: string, url: boolean): Bytes | null {
  if (!(url ? /^[A-Za-z0-9_-]*$/ : /^[A-Za-z0-9+/]*={0,2}$/).test(value)) return null;
  const normalized = url ? value.replaceAll("-", "+").replaceAll("_", "/") : value;
  try {
    return Uint8Array.from(atob(normalized.padEnd(Math.ceil(normalized.length / 4) * 4, "=")), (char) => char.charCodeAt(0));
  } catch {
    return null;
  }
}

async function sha256(value: string) {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value)));
}

function hex(bytes: Bytes) {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

function bytesEqual(left: Bytes, right: Bytes) {
  return left.length === right.length && left.every((byte, index) => byte === right[index]);
}

function githubHeaders(token: string) {
  return {
    authorization: `Bearer ${token}`,
    accept: "application/vnd.github+json",
    "x-github-api-version": "2022-11-28",
    "user-agent": "team-machine-supporter",
    "content-type": "application/json",
  };
}

function inlineCode(value: string) {
  return value ? `\`${value.replaceAll("`", "'")}\`` : "unknown";
}

function boundedString(value: unknown, name: string, min: number, max: number): string {
  if (typeof value !== "string" || value.trim().length < min || value.length > max) {
    throw new SupporterError(400, `${name} must be a string of ${min} to ${max} characters`);
  }
  return value.trim();
}

function required<T>(value: T | undefined): T {
  if (value === undefined || value === "") throw new SupporterError(503, "supporter fulfillment is not configured");
  return value;
}

function requiredRepo(value: string | undefined): string {
  const repo = required(value);
  if (!/^[A-Za-z0-9-]+\/[A-Za-z0-9._-]+$/.test(repo)) throw new SupporterError(503, "supporter repository is misconfigured");
  return repo;
}

function hasExactKeys(value: Record<string, unknown>, keys: readonly string[]) {
  return Object.keys(value).length === keys.length && keys.every((key) => key in value);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

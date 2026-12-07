import { expect, test } from "bun:test";

import { SUPPORTER_BUNDLE_ID, SUPPORTER_PRODUCT_ID, supporterResponse, type SupporterEnv } from "./fulfillment";

const NOW = Date.UTC(2026, 11, 1);
const DAY = 24 * 60 * 60 * 1000;

test("supporter bug reports accept an App Store signed transaction and reject forged or inactive ones", async () => {
  const chain = await appleFormatChain();
  const otherChain = await appleFormatChain();
  const env: SupporterEnv = { SUPPORTER_ISSUE_REPO: "owner/issues", SUPPORTER_ISSUES_GITHUB_TOKEN: "issue-token" };
  const github: { url: string; body: any }[] = [];
  const fetcher = (async (url: string, init?: RequestInit) => {
    github.push({ url, body: JSON.parse(String(init?.body)) });
    return Response.json({ html_url: "https://github.com/owner/issues/issues/7" }, { status: 201 });
  }) as typeof fetch;
  const diagnostics = { app: "1.0 (42)", os: "iOS 26.1", daemon: "0.9.3" };
  const report = (jws: string, overrides: Partial<SupporterEnv> = {}, root = chain.root, extra: Record<string, unknown> = {}) =>
    supporterResponse(
      new Request("https://teammachine.sh/supporter/bug-report", {
        method: "POST",
        body: JSON.stringify({ jws, title: "Crash on open", body: "steps", diagnostics, ...extra }),
      }),
      { ...env, ...overrides },
      { appleRoot: root, fetch: fetcher, now: () => NOW },
    ) as Promise<Response>;
  const jws = await chain.sign(transaction());

  expect(await json(await report(jws))).toEqual({ issueUrl: "https://github.com/owner/issues/issues/7" });
  expect(github[0].url).toBe("https://api.github.com/repos/owner/issues/issues");
  const issue = github[0].body as { title: string; labels: string[]; body: string };
  expect(issue.labels).toEqual(["priority-supporter"]);
  expect(issue.body).toContain("iOS 26.1");
  expect(issue.body).not.toContain("1000000000000001");
  expect((await report(jws, {}, chain.root, { diagnostics: { ...diagnostics, transcript: "secret" } })).status).toBe(400);
  expect((await report(jws, {}, chain.root, { extra: 1 })).status).toBe(400);

  expect((await report(jws, {}, otherChain.root)).status).toBe(401);
  const [header, , signature] = jws.split(".");
  const forged = `${header}.${base64url(JSON.stringify(transaction({ expiresDate: NOW + 365 * DAY })))}.${signature}`;
  expect((await report(forged)).status).toBe(401);
  const sandbox = await chain.sign(transaction({ environment: "Sandbox" }));
  expect((await report(sandbox)).status).toBe(403);
  expect((await report(sandbox, { SUPPORTER_STOREKIT_TESTING: "true" })).status).toBe(200);
  expect((await report(await chain.sign(transaction({ expiresDate: NOW - 1 })))).status).toBe(403);
  expect((await report(await chain.sign(transaction({ revocationDate: NOW - DAY })))).status).toBe(403);
  expect((await report(await chain.sign(transaction({ productId: "other" })))).status).toBe(403);
  expect((await report(await chain.sign(transaction(), { leafMarker: false }))).status).toBe(401);
});

async function json(response: Response): Promise<unknown> {
  return response.json();
}

function transaction(overrides: Record<string, unknown> = {}) {
  return {
    transactionId: "1000000000000009",
    originalTransactionId: "1000000000000001",
    bundleId: SUPPORTER_BUNDLE_ID,
    productId: SUPPORTER_PRODUCT_ID,
    purchaseDate: NOW - DAY,
    expiresDate: NOW + 364 * DAY,
    type: "Auto-Renewable Subscription",
    environment: "Production",
    signedDate: NOW - DAY,
    ...overrides,
  };
}

// a chain shaped like the App Store's: P-384 root, P-256 intermediate with
// apple's intermediate marker, P-256 leaf with the receipt-signing marker.
async function appleFormatChain() {
  const root = await ecKey("P-384");
  const intermediate = await ecKey("P-256");
  const leaf = await ecKey("P-256");
  const rootDer = await certificate({ subject: "Test Root", issuer: "Test Root", key: root, signer: root, hash: "SHA-384", ca: true });
  const intermediateDer = await certificate({
    subject: "Test WWDR", issuer: "Test Root", key: intermediate, signer: root, hash: "SHA-384", ca: true, marker: "1.2.840.113635.100.6.2.1",
  });
  const leafDer = async (leafMarker: boolean) => certificate({
    subject: "Test Signer", issuer: "Test WWDR", key: leaf, signer: intermediate, hash: "SHA-256",
    ...(leafMarker ? { marker: "1.2.840.113635.100.6.11.1" } : {}),
  });
  const marked = await leafDer(true);
  return {
    root: base64(rootDer),
    async sign(payload: unknown, options = { leafMarker: true }) {
      const x5c = [options.leafMarker ? marked : await leafDer(false), intermediateDer, rootDer].map(base64);
      const signingInput = `${base64url(JSON.stringify({ alg: "ES256", x5c }))}.${base64url(JSON.stringify(payload))}`;
      const signature = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, leaf.privateKey, new TextEncoder().encode(signingInput));
      return `${signingInput}.${base64url(new Uint8Array(signature))}`;
    },
  };
}

function ecKey(namedCurve: "P-256" | "P-384") {
  return crypto.subtle.generateKey({ name: "ECDSA", namedCurve }, true, ["sign", "verify"]) as Promise<CryptoKeyPair>;
}

async function certificate(options: {
  subject: string; issuer: string; key: CryptoKeyPair; signer: CryptoKeyPair; hash: "SHA-256" | "SHA-384"; ca?: boolean; marker?: string;
}) {
  const signatureAlgorithm = seq(oid(options.hash === "SHA-256" ? "1.2.840.10045.4.3.2" : "1.2.840.10045.4.3.3"));
  const extensions = [
    ...(options.ca ? [seq(oid("2.5.29.19"), tlv(0x01, [0xff]), tlv(0x04, seq(tlv(0x01, [0xff]))))] : []),
    ...(options.marker ? [seq(oid(options.marker), tlv(0x04, [0x05, 0x00]))] : []),
  ];
  const tbs = seq(
    tlv(0xa0, tlv(0x02, [2])),
    tlv(0x02, [1]),
    signatureAlgorithm,
    name(options.issuer),
    seq(utcTime(NOW - 365 * DAY), utcTime(NOW + 10 * 365 * DAY)),
    name(options.subject),
    new Uint8Array(await crypto.subtle.exportKey("spki", options.key.publicKey)),
    tlv(0xa3, seq(...extensions)),
  );
  const raw = new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: options.hash }, options.signer.privateKey, tbs));
  const half = raw.length / 2;
  const signature = seq(derInteger(raw.subarray(0, half)), derInteger(raw.subarray(half)));
  return seq(tbs, signatureAlgorithm, tlv(0x03, [0, ...signature]));
}

function tlv(tag: number, ...parts: ArrayLike<number>[]) {
  const body = parts.flatMap((part) => Array.from(part));
  const length = body.length < 128 ? [body.length] : body.length < 256 ? [0x81, body.length] : [0x82, body.length >> 8, body.length & 0xff];
  return new Uint8Array([tag, ...length, ...body]);
}

function seq(...parts: ArrayLike<number>[]) {
  return tlv(0x30, ...parts);
}

function oid(dotted: string) {
  const [first, second, ...rest] = dotted.split(".").map(Number);
  const bytes = [first * 40 + second];
  for (const value of rest) {
    const chunk = [value & 0x7f];
    for (let remaining = Math.floor(value / 128); remaining > 0; remaining = Math.floor(remaining / 128)) chunk.unshift((remaining & 0x7f) | 0x80);
    bytes.push(...chunk);
  }
  return tlv(0x06, bytes);
}

function name(commonName: string) {
  return seq(tlv(0x31, seq(oid("2.5.4.3"), tlv(0x0c, new TextEncoder().encode(commonName)))));
}

function utcTime(ms: number) {
  return tlv(0x17, new TextEncoder().encode(new Date(ms).toISOString().replace(/^\d\d|[-:T]|\.\d+/g, "")));
}

function derInteger(bytes: Uint8Array) {
  let value = Array.from(bytes);
  while (value.length > 1 && value[0] === 0 && value[1] < 0x80) value = value.slice(1);
  return tlv(0x02, value[0] >= 0x80 ? [0, ...value] : value);
}

function base64(bytes: Uint8Array) {
  return btoa(String.fromCharCode(...bytes));
}

function base64url(value: string | Uint8Array) {
  const bytes = typeof value === "string" ? new TextEncoder().encode(value) : value;
  return base64(bytes).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

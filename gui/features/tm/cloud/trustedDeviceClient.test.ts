import type { FetchRequest } from "../types";
import assert from "node:assert/strict";

import { encodeBase64URL } from "../encryption/encoding";
import { generateDeviceKeyMaterial } from "../encryption/enrollmentCrypto";
import {
  displayTrustedDeviceFingerprint,
  pollTrustedDeviceStatus,
  submitTrustedDeviceRequest,
  TrustedDeviceError,
  type TrustedDeviceErrorKind,
} from "./trustedDeviceClient";

assert.equal(
  displayTrustedDeviceFingerprint("uYZidKVKcgxTPM30oDPZ1nOf4IcXXo7JtfKMYeLEv8Y"),
  "uYZi dKVK cgxT PM30 oDPZ 1nOf 4IcX Xo7J tfKM YeLE v8Y",
  "mobile and the CLI use the same complete fingerprint grouping",
);

// The trusted-device client's parsing + status-class handling + record-match are
// pure logic tested here against the SPEC's exact response shapes (plans/
// cloud-pairing-registry.md). The REAL-endpoint auth fail-closed is validated
// separately against the live daemon (see trustedDeviceClient.live-check). These
// tests lock: every non-success status becomes its typed fail-closed error, and a
// daemon echoing a different device/key is rejected.

const randomBytes = (length: number) => crypto.getRandomValues(new Uint8Array(length));
const networkID = "cmdnet";
const deviceID = "phone-1";
const key = generateDeviceKeyMaterial({ deviceID, randomBytes, createdAtMs: 0 });
const recipient = { public_key: encodeBase64URL(key.publicKey), key_fingerprint: key.keyFingerprint };
// request ids are 128-bit (16-byte) base64url per the spec.
const REQ = encodeBase64URL(new Uint8Array(16).fill(7));
const REQ2 = encodeBase64URL(new Uint8Array(16).fill(8));
const pairingUrl = "http://100.64.0.1:7777";
const daemonBearer = "daemon-bearer";

function respond(status: number, body: unknown): FetchRequest {
  return (async () =>
    new Response(body === undefined ? "" : JSON.stringify(body), {
      status,
      headers: { "content-type": "application/json" },
    }));
}

function pendingRecord(overrides: Record<string, unknown> = {}) {
  return {
    version: 1,
    state: "pending",
    request_id: REQ,
    network_id: networkID,
    device_id: deviceID,
    public_key: recipient.public_key,
    key_fingerprint: recipient.key_fingerprint,
    requested_at_ms: 1,
    expires_at_ms: 2,
    ...overrides,
  };
}

function activeRecord(overrides: Record<string, unknown> = {}) {
  return {
    version: 1,
    state: "active",
    request_id: REQ,
    network_id: networkID,
    device_id: deviceID,
    public_key: recipient.public_key,
    key_fingerprint: recipient.key_fingerprint,
    requested_at_ms: 1,
    paired_at_ms: 3,
    ...overrides,
  };
}

async function submitWith(fetchImpl: FetchRequest) {
  return submitTrustedDeviceRequest({ pairingUrl, daemonBearer, networkID, deviceID, recipient, fetch: fetchImpl });
}

async function expectKind(promise: Promise<unknown>, kind: TrustedDeviceErrorKind) {
  await assert.rejects(promise, (error: unknown) => {
    assert.ok(error instanceof TrustedDeviceError, `expected TrustedDeviceError, got ${error}`);
    assert.equal((error as TrustedDeviceError).kind, kind);
    return true;
  });
}

// 202 pending -> returns the pending record.
{
  const record = await submitWith(respond(202, pendingRecord()));
  assert.equal(record.state, "pending");
  assert.equal(record.request_id, REQ);
}

// 200 active -> returns the active record.
{
  const record = await submitWith(respond(200, activeRecord()));
  assert.equal(record.state, "active");
  assert.equal((record as { paired_at_ms: number }).paired_at_ms, 3);
}

// a record for a DIFFERENT device/key -> record-mismatch (daemon can't echo a
// different identity than we requested).
{
  const other = generateDeviceKeyMaterial({ deviceID: "phone-2", randomBytes, createdAtMs: 0 });
  await expectKind(
    submitWith(respond(202, pendingRecord({ device_id: "phone-2", public_key: encodeBase64URL(other.publicKey), key_fingerprint: other.keyFingerprint }))),
    "record-mismatch",
  );
}

// every non-success status maps to its typed fail-closed error.
await expectKind(submitWith(respond(401, { error: "unauthorized" })), "unauthorized");
await expectKind(submitWith(respond(409, {})), "conflict");
await expectKind(submitWith(respond(413, {})), "too-large");
await expectKind(submitWith(respond(400, {})), "malformed");
await expectKind(submitWith(respond(500, {})), "storage");
await expectKind(submitWith(respond(404, {})), "unknown");
await expectKind(submitWith(respond(410, { version: 1, state: "gone", request_id: REQ, reason: "denied" })), "denied");
await expectKind(submitWith(respond(410, { version: 1, state: "gone", request_id: REQ, reason: "expired" })), "expired");
// the 410 gone body is exact-parsed: an invalid, missing, or extra-field reason is
// malformed (NOT a retryable expiry).
await expectKind(submitWith(respond(410, { version: 1, state: "gone", request_id: REQ, reason: "garbage" })), "malformed");
await expectKind(submitWith(respond(410, { version: 1, state: "gone", request_id: REQ })), "malformed");
await expectKind(submitWith(respond(410, { version: 1, state: "gone", request_id: REQ, reason: "expired", extra: "x" })), "malformed");
// the 410 request_id must also be a canonical 128-bit base64url id.
await expectKind(submitWith(respond(410, { version: 1, state: "gone", request_id: "not-a-128-bit-id", reason: "expired" })), "malformed");

// malformed success bodies are rejected.
await expectKind(submitWith(respond(202, pendingRecord({ extra: "x" }))), "malformed");
await expectKind(submitWith(respond(202, pendingRecord({ key_fingerprint: "wrongfingerprint" }))), "malformed");

// HTTP status must agree with record state: 202 is pending, 200 is active.
await expectKind(submitWith(respond(202, activeRecord())), "malformed");
await expectKind(submitWith(respond(200, pendingRecord())), "malformed");

// empty id strings and non-positive-integer timestamps are malformed.
await expectKind(submitWith(respond(202, pendingRecord({ request_id: "" }))), "malformed");
await expectKind(submitWith(respond(202, pendingRecord({ device_id: "" }))), "malformed");
await expectKind(submitWith(respond(202, pendingRecord({ requested_at_ms: 0 }))), "malformed");
await expectKind(submitWith(respond(202, pendingRecord({ expires_at_ms: "bad" }))), "malformed");
await expectKind(submitWith(respond(200, activeRecord({ paired_at_ms: [1] }))), "malformed");
await expectKind(submitWith(respond(200, activeRecord({ paired_at_ms: 0 }))), "malformed");

// timestamps must be ordered relative to the request time, not just individually
// positive: a pending record expiring BEFORE it was requested, or an active record
// paired BEFORE it was requested, is nonsensical and rejected as malformed.
await expectKind(submitWith(respond(202, pendingRecord({ requested_at_ms: 10, expires_at_ms: 1 }))), "malformed");
await expectKind(submitWith(respond(200, activeRecord({ requested_at_ms: 10, paired_at_ms: 1 }))), "malformed");
// pending expiry must be STRICTLY after the request; active pairing may be AT the
// request instant (>=). These boundary cases pin the strict-vs-inclusive split.
await expectKind(submitWith(respond(202, pendingRecord({ requested_at_ms: 5, expires_at_ms: 5 }))), "malformed");
{
  const atInstant = await submitWith(respond(200, activeRecord({ requested_at_ms: 5, paired_at_ms: 5 })));
  assert.equal(atInstant.state, "active");
}

// request_id must be a 128-bit (16-byte) base64url id; public_key a 32-byte one.
await expectKind(submitWith(respond(202, pendingRecord({ request_id: "not-a-128-bit-id" }))), "malformed");
await expectKind(submitWith(respond(202, pendingRecord({ public_key: "shortkey" }))), "malformed");

// network_id / device_id must match the daemon's identifier alphabet — rejected as
// malformed even when the caller's expected id is equally malformed (the format
// check, not the record-match, is what rejects it).
await expectKind(
  submitTrustedDeviceRequest({ pairingUrl, daemonBearer, networkID: "bad network!", deviceID, recipient, fetch: respond(202, pendingRecord({ network_id: "bad network!" })) }),
  "malformed",
);
await expectKind(
  submitTrustedDeviceRequest({ pairingUrl, daemonBearer, networkID, deviceID: "bad/device", recipient, fetch: respond(202, pendingRecord({ device_id: "bad/device" })) }),
  "malformed",
);

// an empty bearer fails closed before any request.
await expectKind(
  submitTrustedDeviceRequest({ pairingUrl, daemonBearer: "", networkID, deviceID, recipient, fetch: respond(202, pendingRecord()) }),
  "unauthorized",
);

// poll: 202 pending / 200 active / 410 gone / 404 unknown, and it verifies the
// returned record is for the SAME request id + device/key, and rejects an empty
// bearer.
function pollWith(requestID: string, fetchImpl: FetchRequest, bearer = daemonBearer) {
  return pollTrustedDeviceStatus({ pairingUrl, daemonBearer: bearer, requestID, networkID, deviceID, recipient, fetch: fetchImpl });
}
{
  const pending = await pollWith(REQ, respond(202, pendingRecord()));
  assert.equal(pending.state, "pending");
  const active = await pollWith(REQ, respond(200, activeRecord()));
  assert.equal(active.state, "active");
  await expectKind(pollWith(REQ, respond(410, { version: 1, state: "gone", request_id: REQ, reason: "expired" })), "expired");
  await expectKind(pollWith(REQ, respond(404, {})), "unknown");

  // a status for a DIFFERENT request id must be rejected.
  await expectKind(pollWith(REQ, respond(202, pendingRecord({ request_id: REQ2 }))), "record-mismatch");
  // a status for a DIFFERENT device/key must be rejected.
  const other = generateDeviceKeyMaterial({ deviceID: "phone-2", randomBytes, createdAtMs: 0 });
  await expectKind(
    pollWith(REQ, respond(200, activeRecord({ device_id: "phone-2", public_key: encodeBase64URL(other.publicKey), key_fingerprint: other.keyFingerprint }))),
    "record-mismatch",
  );
  // an empty bearer fails closed before any request.
  await expectKind(pollWith(REQ, respond(202, pendingRecord()), ""), "unauthorized");
  // HTTP status must agree with record state on poll too.
  await expectKind(pollWith(REQ, respond(202, activeRecord())), "malformed");
  await expectKind(pollWith(REQ, respond(200, pendingRecord())), "malformed");
  // a 410 for a DIFFERENT request id is a mismatch, not this request's expiry;
  // an invalid reason is malformed, not a retryable expiry.
  await expectKind(pollWith(REQ, respond(410, { version: 1, state: "gone", request_id: REQ2, reason: "expired" })), "record-mismatch");
  await expectKind(pollWith(REQ, respond(410, { version: 1, state: "gone", request_id: REQ, reason: "garbage" })), "malformed");
}

console.log("trustedDeviceClient.test.ts: submit + poll status classes + record-match verified");

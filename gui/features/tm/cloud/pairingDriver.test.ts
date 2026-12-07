import assert from "node:assert/strict";

import { encodeBase64URL } from "../encryption/encoding";
import { generateDeviceKeyMaterial } from "../encryption/enrollmentCrypto";
import { runTrustedDevicePairing } from "./pairingDriver";

// The driver is a state machine over a human-paced approval, so the cases that
// matter are the ones that are NOT "owner approved instantly": pausing without
// losing the request, backing off, and treating every error as terminal.
//
// Injected now/sleep mean no real timers; a scripted fetch means no real daemon.

const randomBytes = (length: number) => crypto.getRandomValues(new Uint8Array(length));
const networkID = "cmdnet";
const deviceID = "phone-1";
const key = generateDeviceKeyMaterial({ deviceID, randomBytes, createdAtMs: 0 });
const recipient = { public_key: encodeBase64URL(key.publicKey), key_fingerprint: key.keyFingerprint };
const REQ = encodeBase64URL(new Uint8Array(16).fill(7));
const pairingUrl = "http://100.64.0.1:7777";
const daemonBearer = "daemon-bearer";

const pending = {
  version: 1, state: "pending", request_id: REQ, network_id: networkID, device_id: deviceID,
  public_key: recipient.public_key, key_fingerprint: recipient.key_fingerprint,
  requested_at_ms: 1, expires_at_ms: 2,
};
const active = {
  version: 1, state: "active", request_id: REQ, network_id: networkID, device_id: deviceID,
  public_key: recipient.public_key, key_fingerprint: recipient.key_fingerprint,
  requested_at_ms: 1, paired_at_ms: 3,
};

// a scripted fetch: each entry is [status, body], consumed in order. Records the
// request method+url so we can prove what was and was NOT called.
function scripted(script: readonly (readonly [number, unknown])[]) {
  const calls: string[] = [];
  let i = 0;
  const fetchImpl = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : String(input);
    calls.push(`${(init?.method ?? "GET").toUpperCase()} ${url.includes("/requests/") ? "poll" : "submit"}`);
    const entry = script[Math.min(i, script.length - 1)];
    i += 1;
    return new Response(JSON.stringify(entry[1]), {
      status: entry[0],
      headers: { "content-type": "application/json" },
    });
  });
  return { fetchImpl, calls: () => calls };
}

// a controllable clock + sleep that advances it, so backoff is observable.
function clock(startMs = 0) {
  let t = startMs;
  const delays: number[] = [];
  return {
    now: () => t,
    sleep: async (ms: number) => { delays.push(ms); t += ms; },
    delays: () => delays,
    advance: (ms: number) => { t += ms; },
  };
}

const base = { pairingUrl, daemonBearer, networkID, deviceID, recipient };

// the daemon already trusts this device: active on submit, no polling at all.
{
  const s = scripted([[200, active]]);
  const c = clock();
  const reported: unknown[] = [];
  const out = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    sleep: c.sleep,
    fetch: s.fetchImpl,
    onPending: (record) => reported.push(record),
  });
  assert.equal(out.status, "active");
  assert.deepEqual(s.calls(), ["POST submit"]);
  assert.deepEqual(c.delays(), []);
  assert.deepEqual(reported, [], "an already-active device needs no approval prompt");
}

// pending, then approved on the second poll. Backoff is 1s then 2s.
{
  const s = scripted([[202, pending], [202, pending], [200, active]]);
  const c = clock();
  const reported: unknown[] = [];
  const out = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    sleep: c.sleep,
    fetch: s.fetchImpl,
    onPending: (record) => reported.push(record),
  });
  assert.equal(out.status, "active");
  assert.deepEqual(s.calls(), ["POST submit", "GET poll", "GET poll"]);
  assert.deepEqual(c.delays(), [1000, 2000]);
  assert.deepEqual(reported, [pending], "the caller sees the exact pending record once");
}

// backoff climbs 1s,2s,4s then CAPS at 5s rather than growing unbounded, and the
// final sleep is TRIMMED so the total never overshoots the window (a plain
// backoff would sleep 5s past a 20s budget and make it 22s).
{
  const s = scripted([[202, pending]]);
  const c = clock();
  const out = await runTrustedDevicePairing({
    ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl, windowMs: 20_000,
  });
  assert.equal(out.status, "paused");
  assert.deepEqual(c.delays(), [1000, 2000, 4000, 5000, 5000, 3000]);
  assert.equal(
    c.delays().reduce((a, b) => a + b, 0),
    20_000,
    "polling consumes exactly the window, never more",
  );
}

// backgrounded BEFORE anything happens: do not even submit. Submitting is not a
// read — it prompts the OWNER to approve in a terminal — so firing it for a
// backgrounded app would prompt a human for something nobody is waiting on.
// Nothing was created, so there is nothing to resume.
{
  const s = scripted([[202, pending]]);
  const c = clock();
  const out = await runTrustedDevicePairing({
    ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl, shouldContinue: () => false,
  });
  assert.equal(out.status, "not-started");
  assert.equal(out.status === "not-started" && out.reason, "backgrounded");
  assert.deepEqual(s.calls(), [], "a backgrounded caller must not prompt the owner");
  assert.deepEqual(c.delays(), []);
}

// a window that already elapsed likewise submits nothing.
{
  const s = scripted([[202, pending]]);
  const c = clock(1_000);
  const out = await runTrustedDevicePairing({
    ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl, windowMs: 0,
  });
  assert.equal(out.status, "not-started");
  assert.equal(out.status === "not-started" && out.reason, "window-expired");
  assert.deepEqual(s.calls(), []);
}

// backgrounded DURING the wait: the request EXISTS by then, so this is a
// resumable pause that hands back its id (distinct from not-started).
{
  const s = scripted([[202, pending]]);
  const c = clock();
  let checks = 0;
  const out = await runTrustedDevicePairing({
    ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl,
    // true for the entry gate and the pre-sleep check, false once we wake.
    shouldContinue: () => { checks += 1; return checks <= 2; },
  });
  assert.equal(out.status, "paused");
  assert.equal(out.status === "paused" && out.reason, "backgrounded");
  assert.equal(out.status === "paused" && out.resume.requestID, REQ, "a resumable pause carries its id");
  assert.deepEqual(s.calls(), ["POST submit"], "it had already submitted before backgrounding");
}

// the client window bounds polling: pause with the id rather than polling forever.
{
  const s = scripted([[202, pending]]);
  const c = clock();
  const out = await runTrustedDevicePairing({
    ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl, windowMs: 2_500,
  });
  assert.equal(out.status, "paused");
  assert.equal(out.status === "paused" && out.reason, "window-expired");
  assert.equal(out.status === "paused" && out.resume.requestID, REQ);
}

// resume: poll the retained id WITHOUT submitting again, so the owner is not
// asked to approve a second request.
{
  const s = scripted([[202, pending], [200, active]]);
  const c = clock();
  const reported: unknown[] = [];
  const out = await runTrustedDevicePairing({
    ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl,
    resume: { requestID: REQ, remainingWindowMs: 60_000 },
    onPending: (record) => reported.push(record),
  });
  assert.equal(out.status, "active");
  assert.deepEqual(s.calls(), ["GET poll", "GET poll"]);
  assert.deepEqual(reported, [pending], "resume resurfaces a pending approval once");
}

// background/resume carries the original foreground budget. The first call
// spends 2.5s, then the resumed call gets only the remaining 2.5s instead of a
// fresh five minutes.
{
  const first = scripted([[202, pending]]);
  const c = clock();
  let checks = 0;
  const paused = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    sleep: c.sleep,
    fetch: first.fetchImpl,
    windowMs: 5_000,
    shouldContinue: () => {
      checks += 1;
      return checks <= 4;
    },
  });
  assert.equal(paused.status, "paused");
  assert.equal(paused.status === "paused" && paused.resume.remainingWindowMs, 4_000);

  const second = scripted([[202, pending]]);
  const resumed = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    sleep: c.sleep,
    fetch: second.fetchImpl,
    resume: paused.status === "paused" ? paused.resume : undefined,
  });
  assert.equal(resumed.status, "paused");
  assert.equal(resumed.status === "paused" && resumed.reason, "window-expired");
  assert.deepEqual(second.calls(), ["GET poll", "GET poll"]);
  assert.equal(c.now(), 5_000, "resume cannot extend the original foreground budget");
}

// A background transition during backoff freezes the budget at the transition,
// rather than charging the rest of the sleeping/network wall time to foreground.
{
  const s = scripted([[202, pending]])
  const c = clock()
  let foreground = true
  let notifyBackground: (() => void) | undefined
  const paused = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    fetch: s.fetchImpl,
    windowMs: 5_000,
    shouldContinue: () => foreground,
    subscribeBackground: (listener) => {
      notifyBackground = listener
      return () => {
        notifyBackground = undefined
      }
    },
    sleep: async (ms) => {
      c.advance(250)
      foreground = false
      notifyBackground?.()
      c.advance(ms - 250)
    },
  })
  assert.equal(paused.status, 'paused')
  assert.equal(paused.status === 'paused' && paused.resume.remainingWindowMs, 4_750)
}

// network waits consume the same budget as sleep. A daemon response that arrives
// after the deadline is never accepted as an active pairing.
{
  const c = clock();
  const fetchImpl = (async () => {
    c.advance(2_000);
    return new Response(JSON.stringify(active), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  });
  const out = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    sleep: c.sleep,
    fetch: fetchImpl,
    windowMs: 1_000,
  });
  assert.equal(out.status, "paused");
  assert.equal(out.status === "paused" && out.reason, "window-expired");
}

// Backgrounding during a network await aborts it immediately and preserves the
// remaining foreground budget. The response is never allowed to activate later.
{
  const c = clock()
  let foreground = true
  let notifyBackground: (() => void) | undefined
  let aborted = false
  const fetchImpl = (async (_input: RequestInfo | URL, init?: RequestInit) =>
    new Promise<Response>((_resolve, reject) => {
      init?.signal?.addEventListener('abort', () => {
        aborted = true
        reject(new DOMException('aborted', 'AbortError'))
      })
      foreground = false
      notifyBackground?.()
    }))
  const out = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    sleep: c.sleep,
    fetch: fetchImpl,
    shouldContinue: () => foreground,
    subscribeBackground: (listener) => {
      notifyBackground = listener
      return () => {
        notifyBackground = undefined
      }
    },
  })
  assert.equal(out.status, 'not-started')
  assert.equal(out.status === 'not-started' && out.reason, 'backgrounded')
  assert.equal(aborted, true)
  assert.equal(c.now(), 0, 'background wall time does not consume foreground budget')
}

// callers may tighten production's five-minute window but cannot lengthen it.
{
  const s = scripted([[202, pending]]);
  const c = clock();
  const out = await runTrustedDevicePairing({
    ...base,
    now: c.now,
    sleep: c.sleep,
    fetch: s.fetchImpl,
    windowMs: 60 * 60 * 1_000,
  });
  assert.equal(out.status, "paused");
  assert.equal(c.now(), 5 * 60 * 1_000);
}

// every error is terminal and carries its kind: denial, expiry, refusal.
for (const [status, body, kind] of [
  [401, { error: "unauthorized" }, "unauthorized"],
  [409, {}, "conflict"],
  [410, { version: 1, state: "gone", request_id: REQ, reason: "denied" }, "denied"],
] as const) {
  const s = scripted([[status, body]]);
  const c = clock();
  const out = await runTrustedDevicePairing({ ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl });
  assert.equal(out.status, "failed");
  assert.equal(out.status === "failed" && out.kind, kind);
}

// an error that arrives DURING polling is terminal too — no retrying past a
// refusal.
{
  const s = scripted([[202, pending], [410, { version: 1, state: "gone", request_id: REQ, reason: "expired" }]]);
  const c = clock();
  const out = await runTrustedDevicePairing({ ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl });
  assert.equal(out.status, "failed");
  assert.equal(out.status === "failed" && out.kind, "expired");
}

// an unknown/malformed 410 is a HARD STOP reported as malformed, never treated as
// a retryable expiry.
{
  const s = scripted([[410, { version: 1, state: "gone", request_id: REQ, reason: "garbage" }]]);
  const c = clock();
  const out = await runTrustedDevicePairing({ ...base, now: c.now, sleep: c.sleep, fetch: s.fetchImpl });
  assert.equal(out.status, "failed");
  assert.equal(out.status === "failed" && out.kind, "malformed");
}

// a transport throw (not a TrustedDeviceError) is still terminal: we do not know
// what happened, so we must not keep asking.
{
  const c = clock();
  const out = await runTrustedDevicePairing({
    ...base, now: c.now, sleep: c.sleep,
    fetch: (async () => { throw new Error("socket closed"); }),
  });
  assert.equal(out.status, "failed");
  assert.equal(out.status === "failed" && out.kind, "unexpected");
}

console.log("pairingDriver.test.ts: submit/poll/backoff/pause/resume + terminal errors verified");

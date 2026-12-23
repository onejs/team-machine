// durable on-device diagnostics log (native).
//
// the in-memory diagnostics ring (diagnostics.ts) dies with the app, so a failure
// that happens while the phone is away from home — the exact case we can never
// see — leaves nothing to debug once the app is backgrounded/killed. this module
// mirrors every diagnostic event to a rolling file in the app's document dir and
// ships the backlog to the daemon the next time it connects (usually back on LAN).
// the daemon appends it under ~/.team-machine/logs/device-logs/, so an away-from-home
// failure becomes readable after the fact.
//
// design: append-only JSONL with a monotonic `seq`; `lastUploadedSeq` is the
// resume cursor so a reconnect only ships new events. the file is size-capped and
// rotated (unsent tail + a recent context tail kept) so it can't grow without
// bound on a device that rarely reconnects. every event is already redacted by
// diagnostics.ts before it reaches here, so no secret hits disk or the wire.

import { One } from 'one'
import { FIXTURE_ONLY } from './storeConfig'
import type { DeviceLogInputEvent } from './deviceLog'
import { oneV3Diagnostics } from './oneV3Diagnostics'

export type { DeviceLogInputEvent } from './deviceLog'

const LOG_NAME = 'team-machine-diagnostics.jsonl'
const META_NAME = 'team-machine-diagnostics.meta.json'
// a generous rolling window — the whole point is a "much longer running log" than
// the 160-event in-memory ring — but bounded so a never-reconnecting device can't
// fill its disk.
const MAX_LOG_BYTES = 8 * 1024 * 1024
// hard cap on on-disk events after a rotation. bounds disk even when the device
// NEVER connects (the offline-failure case): rotation keeps the most recent events
// — the ones near a current failure — and drops the oldest.
const MAX_KEPT_EVENTS = 20000
const FLUSH_DEBOUNCE_MS = 1200
const FORCE_FLUSH_AT = 24
const MAX_UPLOAD_EVENTS = 800
const MAX_BATCH_CHARS = 64 * 1024
// drain a large backlog across a few batches in one connect, oldest-first, so the
// failure events (oldest unsent) actually reach the daemon.
const MAX_UPLOAD_BATCHES_PER_CONNECT = 25
const URGENT_EVENT_RE =
  /error|global_error|reresolved|client_state_lost|schema_drift|conn\.(?:state_transition|drop|fallback|failback)/i

type Meta = {
  seq: number
  lastUploadedSeq: number
  lastUploadedByHost?: Record<string, number>
  deviceId: string
}
type StoredEvent = { seq: number; tsMs: number; name: string; details?: unknown }
type JournalEvent = { seq: number; line: string }
type UploadTarget = {
  root: string
  token?: string
  pin?: string
  uploading: boolean
  retryBatch?: JournalEvent[]
}

const MAX_LIVE_MEMORY_EVENTS = MAX_UPLOAD_EVENTS * 2
let meta: Meta = { seq: 0, lastUploadedSeq: 0, lastUploadedByHost: {}, deviceId: '' }
let hydrated = false
let hydrating: Promise<void> | null = null
const preHydrate: DeviceLogInputEvent[] = []
const pendingLines: string[] = []
const liveEvents: JournalEvent[] = []
let flushTimer: ReturnType<typeof setTimeout> | undefined
let flushQueued = false
let disk = Promise.resolve()
let liveTarget: UploadTarget | undefined

let documentUri: string | undefined

function journalFile(name: string) {
  documentUri ??= One.FileSystem.Paths.document.uri
  return new One.FileSystem.File(documentUri, name)
}

function randomDeviceId(): string {
  let s = ''
  for (let i = 0; i < 16; i += 1) s += Math.floor(Math.random() * 16).toString(16)
  return s
}

function onDisk<T>(action: () => Promise<T>): Promise<T> {
  const result = disk.then(action)
  disk = result.then(() => undefined, () => undefined)
  return result
}

function persistMeta() {
  return journalFile(META_NAME).write(JSON.stringify(meta))
}

async function hydrate(): Promise<void> {
  if (hydrated) return
  if (hydrating) return hydrating
  hydrating = (async () => {
    try {
      const parsed = JSON.parse(await journalFile(META_NAME).text()) as Partial<Meta>
      meta = {
        seq: typeof parsed.seq === 'number' ? parsed.seq : 0,
        lastUploadedSeq: typeof parsed.lastUploadedSeq === 'number' ? parsed.lastUploadedSeq : 0,
        lastUploadedByHost:
          parsed.lastUploadedByHost && typeof parsed.lastUploadedByHost === 'object'
            ? (parsed.lastUploadedByHost as Record<string, number>)
            : {},
        deviceId:
          typeof parsed.deviceId === 'string' && parsed.deviceId
            ? parsed.deviceId
            : randomDeviceId(),
      }
    } catch {
      meta = {
        seq: 0,
        lastUploadedSeq: 0,
        lastUploadedByHost: {},
        deviceId: meta.deviceId || randomDeviceId(),
      }
    }
    hydrated = true
    // events recorded before hydration finished get their seq now, in order,
    // AFTER the persisted seq so they never collide with lines already on disk.
    if (preHydrate.length) {
      for (const event of preHydrate.splice(0, preHydrate.length)) enqueue(event)
    }
  })()
  return hydrating
}

function enqueue(event: DeviceLogInputEvent) {
  meta.seq += 1
  const stored: StoredEvent = {
    seq: meta.seq,
    tsMs: event.tsMs,
    name: event.name,
    details: event.details,
  }
  const line = JSON.stringify(stored)
  pendingLines.push(line)
  liveEvents.push({ seq: meta.seq, line })
  if (liveEvents.length > MAX_LIVE_MEMORY_EVENTS) {
    liveEvents.splice(0, liveEvents.length - MAX_LIVE_MEMORY_EVENTS)
  }
  if (URGENT_EVENT_RE.test(event.name) || pendingLines.length >= FORCE_FLUSH_AT) {
    flushToDisk()
  } else if (!flushTimer) {
    flushTimer = setTimeout(flushToDisk, FLUSH_DEBOUNCE_MS)
  }
}

function flushToDisk() {
  if (flushQueued || !pendingLines.length) return
  flushQueued = true
  void onDisk(async () => {
    flushQueued = false
    await flushPendingLines()
  })
}

async function flushPendingLines() {
  if (flushTimer) {
    clearTimeout(flushTimer)
    flushTimer = undefined
  }
  if (!pendingLines.length) return
  const batch = pendingLines.splice(0, pendingLines.length)
  try {
    // reserve sequence numbers before the append so a restart cannot reuse them.
    await persistMeta()
    await journalFile(LOG_NAME).write(`${batch.join('\n')}\n`, { append: true })
  } catch {
    // keep the batch for a later retry; drop only if the buffer runs away.
    if (pendingLines.length < 2000) pendingLines.unshift(...batch)
    return
  }
  await rotateIfNeeded()
}

function journalSequence(line: string): number | undefined {
  try {
    const seq = JSON.parse(line)?.seq
    if (typeof seq === 'number') return seq
  } catch {}
}

function parseEvents(text: string): JournalEvent[] {
  const out: JournalEvent[] = []
  for (const line of text.split('\n')) {
    const trimmed = line.trim()
    if (!trimmed) continue
    const seq = journalSequence(trimmed)
    if (seq !== undefined) out.push({ seq, line: trimmed })
  }
  return out
}

async function rotateIfNeeded(): Promise<void> {
  try {
    const file = journalFile(LOG_NAME)
    const { size } = await One.FileSystem.getInfo(file.uri)
    if ((size ?? 0) <= MAX_LOG_BYTES) return
    const bytes = await file.bytes()
    const decoder = new TextDecoder()
    const encoder = new TextEncoder()
    const seen = new Set<number>()
    const records: { seq: number; bytes: Uint8Array }[] = []
    // the disk queue holds the snapshot stable while validation yields to input.
    let deadline = performance.now() + 1
    for (let start = 0; start < bytes.length;) {
      if (performance.now() >= deadline) {
        await new Promise<void>((resolve) => setTimeout(resolve, 0))
        deadline = performance.now() + 1
      }
      const newline = bytes.indexOf(10, start)
      const end = newline < 0 ? bytes.length : newline
      const text = decoder.decode(bytes.subarray(start, end))
      const line = text.trim()
      const seq = journalSequence(line)
      if (seq !== undefined && !seen.has(seq)) {
        const record = line === text && newline >= 0
          ? bytes.subarray(start, end + 1)
          : encoder.encode(line + '\n')
        seen.add(seq)
        records.push({ seq, bytes: record })
      }
      start = end + 1
    }

    records.sort((a, b) => b.seq - a.seq)
    let kept = 0
    let length = 0
    for (const record of records) {
      if (kept === MAX_KEPT_EVENTS || length + record.bytes.length > MAX_LOG_BYTES * 0.75) break
      length += record.bytes.length
      kept++
    }
    const tail = new Uint8Array(length)
    let offset = 0
    while (kept > 0) {
      const { bytes: line } = records[--kept]
      tail.set(line, offset)
      offset += line.length
    }
    await file.write(tail)
  } catch {}
}

async function deviceInfo() {
  const info = await One.Device.getInfo().catch(() => null)
  return {
    id: meta.deviceId,
    platform: One.platform,
    osVersion: info?.systemVersion ?? '',
    appVersion: One.Updates.runtimeVersion,
    channel: null,
    updateId: One.Updates.updateId,
  }
}

export function recordToDeviceLog(event: DeviceLogInputEvent): void {
  if (!hydrated) {
    if (preHydrate.length < 500) preHydrate.push(event)
    void hydrate()
    return
  }
  enqueue(event)
}

async function postBatch(
  root: string,
  headers: Record<string, string>,
  batch: JournalEvent[],
  device: Awaited<ReturnType<typeof deviceInfo>>,
): Promise<boolean> {
  try {
    const res = await fetch(`${root}/api/device-logs`, {
      method: 'POST',
      headers,
      body: `{"device":${JSON.stringify(device)},"events":[${batch.map((event) => event.line).join(',')}]}`,
    })
    return res.ok
  } catch {
    return false // offline / unreachable
  }
}

function deviceLogUploadHeaders(token?: string, pin?: string): Record<string, string> {
  const headers: Record<string, string> = {
    'content-type': 'application/json',
    'x-team-machine-client': 'mobile-device-log',
  }
  if (token) headers.authorization = `Bearer ${token}`
  if (pin) headers['x-team-machine-pin'] = pin
  return headers
}

function setNativeUploadDestination(root: string, token?: string, pin?: string) {
  const destination = oneV3Diagnostics?.setDestination
  // an ota can run on a host with the previous three-argument diagnostics bridge.
  if (destination?.length !== 2) return
  destination(token || pin ? `${root}/api/device-logs` : '', deviceLogUploadHeaders(token, pin))
}

export async function flushDeviceLogUploads(
  baseUrl: string,
  token?: string,
  pin?: string
): Promise<void> {
  if (!baseUrl) return
  const root = baseUrl.replace(/\/+$/, '')
  setNativeUploadDestination(root, token, pin)
  const target = liveTarget
  if (target?.root === root && target.token === token && target.pin === pin) {
    await upload(target, true)
  } else {
    await upload({ root, token, pin, uploading: false }, false)
  }
}

export function setDeviceLogUploadTarget(baseUrl: string, token?: string, pin?: string) {
  const root = baseUrl.replace(/\/+$/, '')
  if (root) setNativeUploadDestination(root, token, pin)
  const target: UploadTarget = { root, token, pin, uploading: false }
  liveTarget = target
  return () => {
    if (liveTarget === target) liveTarget = undefined
  }
}

export function requestDeviceLogUpload() {
  if (liveTarget) void upload(liveTarget, true)
}

async function upload(target: UploadTarget, live: boolean): Promise<void> {
  if (target.uploading) return
  target.uploading = true
  try {
    await uploadPending(target, live)
  } finally {
    target.uploading = false
  }
}

function* journalEventsAfter(bytes: Uint8Array, cursor: number): Generator<JournalEvent> {
  const decoder = new TextDecoder()
  let start = 0
  let limit = bytes.length
  // records are appended in sequence order with seq as their first field.
  // only inspect the prefix when seeking past acknowledged records.
  while (cursor > 0 && limit - start > 4096) {
    const middle = Math.floor((start + limit) / 2)
    const line = bytes.lastIndexOf(10, middle - 1) + 1
    const prefix = decoder.decode(bytes.subarray(line, line + 32))
    const match = /^\{"seq":(\d+),/.exec(prefix)
    if (!match) break
    if (Number(match[1]) > cursor) {
      limit = line
    } else {
      const newline = bytes.indexOf(10, middle)
      start = newline < 0 ? bytes.length : newline + 1
    }
  }
  // decode complete lines in small groups, including a final unterminated line.
  while (start < bytes.length) {
    const newline = bytes.indexOf(10, start + 32 * 1024)
    const end = newline < 0 ? bytes.length : newline + 1
    for (const event of parseEvents(decoder.decode(bytes.subarray(start, end)))) {
      if (event.seq > cursor) yield event
    }
    start = end
  }
}

async function* uploadBatches(target: UploadTarget, cursor: number) {
  const retry = target.retryBatch?.filter((event) => event.seq > cursor)
  if (retry?.length) {
    yield retry
    cursor = retry[retry.length - 1].seq
  }
  if (meta.seq <= cursor) return
  let events: Iterable<JournalEvent>
  if (liveEvents.length && liveEvents[0].seq <= cursor + 1) {
    events = liveEvents.filter((event) => event.seq > cursor)
  } else {
    const bytes = await onDisk(async () => {
      await flushPendingLines()
      return journalFile(LOG_NAME).bytes().catch(() => undefined)
    })
    if (!bytes) return
    events = journalEventsAfter(bytes, cursor)
  }
  let batch: JournalEvent[] = []
  let chars = 0
  for (const event of events) {
    if (
      batch.length > 0 &&
      (batch.length === MAX_UPLOAD_EVENTS || chars + event.line.length > MAX_BATCH_CHARS)
    ) {
      yield batch
      batch = []
      chars = 0
    }
    batch.push(event)
    chars += event.line.length
  }
  if (batch.length) yield batch
}

async function uploadPending(target: UploadTarget, live: boolean): Promise<void> {
  const { root, token, pin } = target
  await hydrate()
  const lastUploaded = meta.lastUploadedByHost?.[root] ?? 0
  let device: Awaited<ReturnType<typeof deviceInfo>> | undefined
  const headers = deviceLogUploadHeaders(token, pin)
  // oldest-first so the FAILURE events (the oldest unsent) upload first, not just
  // the most recent; drain a large backlog across a bounded number of batches so a
  // >MAX_UPLOAD_EVENTS backlog is never permanently skipped.
  let uploadedBatches = 0
  for await (const batch of uploadBatches(target, lastUploaded)) {
    if (live && liveTarget !== target) return
    device ??= await deviceInfo()
    if (!(await postBatch(root, headers, batch, device))) {
      if (live) target.retryBatch = batch
      break
    }
    target.retryBatch = undefined
    uploadedBatches++
    const highestSeq = batch[batch.length - 1].seq
    if (!meta.lastUploadedByHost) meta.lastUploadedByHost = {}
    meta.lastUploadedByHost[root] = Math.max(meta.lastUploadedByHost[root] ?? 0, highestSeq)
    meta.lastUploadedSeq = Math.max(meta.lastUploadedSeq, highestSeq)
    await onDisk(async () => {
      try {
        await persistMeta()
      } catch {}
    })
    if (uploadedBatches === MAX_UPLOAD_BATCHES_PER_CONNECT) break
  }
  if (uploadedBatches) {
    const minHostUploaded = Object.values(meta.lastUploadedByHost ?? {}).reduce(
      (min, seq) => Math.min(min, seq),
      meta.lastUploadedSeq,
    )
    while (liveEvents.length > 0 && liveEvents[0].seq <= minHostUploaded) {
      liveEvents.shift()
    }
    await onDisk(rotateIfNeeded)
  }
}

void hydrate()

export async function readBattery(): Promise<Record<string, unknown>> {
  if (FIXTURE_ONLY) return {}
  const { batteryLevel, batteryState } = await One.Battery.getPowerState()
  return { battery: Math.round(batteryLevel * 100), batteryState }
}

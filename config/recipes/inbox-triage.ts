import { spawnSync } from 'node:child_process'
import type { Session, TeamMachine, components } from 'team-machine'
import type { ScriptState, StandingScript } from 'team-machine'

// example standing script: batches warn and critical alerts per lane and hands
// each batch to one triage worker that delivers its verdict to the lane's live
// session. opt in through schedules/inbox-triage.ts.
// args override the caps below as key=value. use runner=<runner> or profile=<id> to choose the triage agent.

type InboxItem = components['schemas']['InboxItem']

const hourMs = 60 * 60_000
const passMs = 60_000
const sender = 'triage'

const defaults = {
  runner: '',
  profile: '',
  // waiting alerts in one lane before they become a batch; doubles for each
  // batch the lane already fired this hour, so a noisy lane coalesces harder.
  batch_after_items: 5,
  // how long the oldest waiting alert may wait, whatever the count. this bound
  // is what guarantees one lonely alert is never stranded.
  batch_after_minutes: 20,
  // a triaged alert that keeps firing this long after its claim waits again.
  re_arm_minutes: 60,
  max_batches_per_hour: 3,
  max_spawns_per_hour: 8,
  max_critical_spawns_per_hour: 6,
  max_critical_spawns_per_lane_hour: 2,
  storm_items: 25,
}
type Config = typeof defaults

// past this a batch is so large that the storm itself is the finding.
const maxBatchThreshold = 40
const maxExpectedIds = 500
// the initial failure counts, so a batch is attempted six times before the lane parks.
const maxRetries = 5
const retryBaseMs = 60_000
const retryMaxMs = 30 * 60_000

export interface Batch {
  batch_id: string
  lane: string
  active_consumer: string
  is_storm: boolean
  item_ids: string[]
  is_retry: boolean
  is_critical: boolean
  suppressed_batches: number
  missing_item_ids: string[]
}

interface FailedBatch {
  batch_id: string
  item_ids: string[]
  is_critical: boolean
  failed_at_ms: number
  retry_count: number
}

interface Parked {
  reason: string
  parked_at_ms: number
  batch_id: string
  item_count: number
}

export interface Lane {
  batches: number[]
  criticals: number[]
  suppressed: number
  failed?: FailedBatch
  parked?: Parked
  // ids this lane counted toward a batch. the inbox is capped, so a storm can
  // evict an alert that was already counted, and the batch must say so rather
  // than triage a short list as if it were the whole incident.
  expected: string[]
}

export type Decision =
  | { kind: 'parked' | 'not_due' | 'no_active_consumer' | 'rate_capped' }
  | { kind: 'ready'; batch: Batch }

export interface DecisionInput {
  lane: string
  now_ms: number
  parked: boolean
  active_consumer: string | null
  waiting_ids: string[]
  critical_waiting_ids: string[]
  missing_item_ids: string[]
  batch_is_due: boolean
  batches_in_last_hour: number
  spend_batches_this_hour: number
  spend_criticals_this_hour: number
  lane_criticals_in_last_hour: number
  suppressed_batches: number
  failed_batch: FailedBatch | null
  config: Config
}

const withinHour = (stamps: number[], now: number) => stamps.filter((at) => now - at < hourMs)
const severity = (item: InboxItem) =>
  item.severity === 'strong' ? 'warn' : item.severity === 'subtle' ? 'info' : item.severity ?? 'info'

// acceptance fixtures and alerts that say no action is needed cost nothing.
export function needsInterpretation(title: string, body: string) {
  const text = `${title}\n${body}`.toLowerCase()
  const lowerTitle = title.toLowerCase()
  return !(
    /acceptance (test|fixture)/.test(text)
    || lowerTitle.startsWith('test:')
    || lowerTitle.includes('[test]')
    || /no action (is )?(needed|required|expected)|informational only/.test(text)
  )
}

export function decideBatch(input: DecisionInput): Decision {
  if (input.parked) return { kind: 'parked' }
  const { config } = input
  const overCap = input.batches_in_last_hour >= config.max_batches_per_hour
    || input.spend_batches_this_hour >= config.max_spawns_per_hour
  const overCriticalCap = input.lane_criticals_in_last_hour >= config.max_critical_spawns_per_lane_hour
    || input.spend_criticals_this_hour >= config.max_critical_spawns_per_hour
  const batch = (fields: Pick<Batch, 'batch_id' | 'item_ids' | 'is_retry' | 'is_critical' | 'is_storm'>): Decision => ({
    kind: 'ready',
    batch: {
      ...fields,
      lane: input.lane,
      active_consumer: input.active_consumer!,
      suppressed_batches: input.suppressed_batches,
      missing_item_ids: input.missing_item_ids,
    },
  })

  const failed = input.failed_batch
  if (failed && (failed.is_critical || input.critical_waiting_ids.length === 0)) {
    const cooldown = Math.min(retryMaxMs, retryBaseMs * 2 ** Math.min(Math.max(0, failed.retry_count - 1), 16))
    if (failed.failed_at_ms > 0 && input.now_ms - failed.failed_at_ms < cooldown) return { kind: 'not_due' }
    if (!input.active_consumer) return { kind: 'no_active_consumer' }
    if (failed.is_critical ? overCriticalCap : overCap) return { kind: 'rate_capped' }
    return batch({
      batch_id: failed.batch_id,
      item_ids: failed.item_ids,
      is_retry: true,
      is_critical: failed.is_critical,
      is_storm: !failed.is_critical && failed.item_ids.length > config.storm_items,
    })
  }

  // critical alerts bypass coalescing: something is down, and the count and
  // cadence bounds are exactly the delay they must not sit behind.
  if (input.critical_waiting_ids.length > 0) {
    if (!input.active_consumer) return { kind: 'no_active_consumer' }
    if (overCriticalCap) return { kind: 'rate_capped' }
    return batch({
      batch_id: `c-${input.lane}-${input.now_ms}`,
      item_ids: input.critical_waiting_ids,
      is_retry: false,
      is_critical: true,
      is_storm: false,
    })
  }

  if (!input.batch_is_due) return { kind: 'not_due' }
  if (!input.active_consumer) return { kind: 'no_active_consumer' }
  if (overCap) return { kind: 'rate_capped' }
  return batch({
    batch_id: `b-${input.lane}-${input.now_ms}`,
    item_ids: input.waiting_ids,
    is_retry: false,
    is_critical: false,
    is_storm: input.waiting_ids.length > config.storm_items,
  })
}

export function composeBrief(batch: Batch, items: InboxItem[]) {
  let out = `Triage ${batch.item_ids.length} alert(s) raised in the \`${batch.lane}\` lane. Batch ${batch.batch_id}.\n\n`
  if (batch.is_critical) {
    out += 'These are `critical`: they bypassed coalescing because something is reported down. Establish first whether it is actually down right now, before explaining why.\n\n'
  }
  if (batch.is_storm) {
    out += 'This batch is past the storm bound, so the VOLUME is the finding. Lead with what is producing this many alerts at once; do not work them one at a time.\n\n'
  }
  if (batch.is_retry) {
    out += 'This is a retry: a worker was assembled for these alerts before and never started, so they may be older than they look.\n\n'
  }
  if (batch.suppressed_batches > 0) {
    out += `This lane hit its hourly triage cap ${batch.suppressed_batches} time(s) while these accumulated, so you are carrying a backlog and this is not the whole of what fired.\n\n`
  }
  if (batch.missing_item_ids.length > 0) {
    out += `${batch.missing_item_ids.length} alert(s) counted toward this batch were evicted from the inbox before you could read them. The list below is SHORT of what actually fired; say what that changes about your confidence.\n\n`
  }
  const byId = new Map(items.map((item) => [item.itemId, item]))
  for (const id of batch.item_ids) {
    const item = byId.get(id)
    if (!item) {
      out += `- [${id}] evicted before it could be read\n`
      continue
    }
    out += `## ${item.title} [${severity(item)}]\n`
    if (item.repeatCount) out += `Fired ${item.repeatCount} more time(s) since it was first raised.\n`
    if (item.sessionId) out += `Raised by session ${item.sessionId}.\n`
    if (item.body) out += `${item.body}\n`
    out += '\n'
  }
  out += 'Report per alert whether it is real and why, then one verdict for the batch.\n\n'
  out += `Deliver your complete verdict to the active consumer session \`${batch.active_consumer}\` in this lane `
    + `by sending a message: \`tm send ${batch.active_consumer} -m "<verdict>"\`. `
    + `Once you have delivered the verdict to \`${batch.active_consumer}\`, stop this session immediately with \`tm finish\`. `
    + 'Do not send or hand off the result to the coordinator, do not write to unread inbox threads, '
    + 'and do not raise another alert unless a new, currently critical fact requires immediate owner action.\n'
  return out
}

// the newest live local session in the lane receives the verdict; triage
// workers never address each other.
function activeConsumer(lane: string, sessions: Session[]) {
  return sessions
    .filter((session) => session.local && session.live && session.scope === lane && !session.slug?.startsWith('triage-'))
    .sort((a, b) => (a.last_state_change_ms ?? 0) - (b.last_state_change_ms ?? 0) || a.started_at_ms - b.started_at_ms)
    .at(-1)
}

function parseConfig(args: string[]): Config {
  const config = { ...defaults }
  for (const arg of args) {
    const [key, value] = arg.split('=', 2) as [keyof Config, string | undefined]
    if (!(key in defaults) || value === undefined) throw new Error(`inbox/triage.ts: unknown argument ${arg}`)
    ;(config as Record<string, string | number>)[key] = typeof defaults[key] === 'number' ? Number(value) : value
  }
  return config
}

export async function pass(tm: TeamMachine, state: ScriptState, config: Config, now = Date.now()) {
  const items = (await tm.inbox.list({ kind: 'alert' })).flatMap((thread) => thread.items)
  const present = new Set(items.map((item) => item.itemId))
  const sessions = await tm.sessions.list()
  const lanes = new Map<string, Lane>()
  for (const key of state.get<string[]>('lanes') ?? []) {
    lanes.set(key, state.get<Lane>(`lane:${key}`) ?? { batches: [], criticals: [], suppressed: 0, expected: [] })
  }
  const claims = state.get<Record<string, number>>('claims') ?? {}
  for (const id of Object.keys(claims)) if (!present.has(id)) delete claims[id]

  const waitingByLane = new Map<string, InboxItem[]>()
  for (const item of items) {
    const lane = item.projectId
    if (!lane || severity(item) === 'info' || !needsInterpretation(item.title, item.body ?? '')) continue
    if (!lanes.has(lane)) lanes.set(lane, { batches: [], criticals: [], suppressed: 0, expected: [] })
    // a claim goes stale once the alert keeps firing past the re-arm window.
    const claimedAt = item.escalatedOk === false ? undefined : item.escalatedAtMs ?? claims[item.itemId]
    if (claimedAt !== undefined && (item.lastRepeatMs ?? 0) <= claimedAt + config.re_arm_minutes * 60_000) continue
    waitingByLane.set(lane, [...(waitingByLane.get(lane) ?? []), item])
  }

  // the fleet-wide cap is a property of every lane at once.
  let spentBatches = 0
  let spentCriticals = 0
  for (const lane of lanes.values()) {
    lane.batches = withinHour(lane.batches, now)
    lane.criticals = withinHour(lane.criticals, now)
    spentBatches += lane.batches.length
    spentCriticals += lane.criticals.length
  }

  for (const [name, lane] of lanes) {
    const waiting = (waitingByLane.get(name) ?? []).sort((a, b) => a.createdAtMs - b.createdAtMs)
    // a park lifts only on new alerts, never on a timer.
    if (lane.parked && items.some((item) => item.projectId === name && item.createdAtMs > lane.parked!.parked_at_ms)) {
      lane.parked = undefined
    }
    lane.expected = [...new Set([...lane.expected, ...waiting.map((item) => item.itemId)])].slice(-maxExpectedIds)
    const critical = waiting.filter((item) => severity(item) === 'critical').map((item) => item.itemId)
    const threshold = Math.min(maxBatchThreshold, Math.max(1, config.batch_after_items * 2 ** Math.min(lane.batches.length, 16)))
    const oldest = waiting[0] ? now - waiting[0].createdAtMs : 0
    const due = waiting.length > 0 && (waiting.length >= threshold || oldest >= config.batch_after_minutes * 60_000)
    if (!lane.parked && !lane.failed && critical.length === 0 && !due) continue
    const consumer = activeConsumer(name, sessions)
    let decision = decideBatch({
      lane: name,
      now_ms: now,
      parked: Boolean(lane.parked),
      active_consumer: consumer?.id ?? null,
      waiting_ids: waiting.map((item) => item.itemId),
      critical_waiting_ids: critical,
      missing_item_ids: lane.expected.filter((id) => !present.has(id)),
      batch_is_due: due,
      batches_in_last_hour: lane.batches.length,
      spend_batches_this_hour: spentBatches,
      spend_criticals_this_hour: spentCriticals,
      lane_criticals_in_last_hour: lane.criticals.length,
      suppressed_batches: lane.suppressed,
      failed_batch: lane.failed ?? null,
      config,
    })
    if (decision.kind === 'ready' && (decision.batch.is_critical
      ? spentCriticals >= config.max_critical_spawns_per_hour
      : spentBatches >= config.max_spawns_per_hour)) {
      decision = { kind: 'rate_capped' }
    }
    if (decision.kind === 'rate_capped' && consumer) {
      if (lane.suppressed === 0) {
        await state.once(`capped:${name}:${lane.batches.at(-1) ?? now}`, (id) => tm.mail.send(consumer.id, {
          from: sender,
          client_message_id: id,
          body: `[triage] ${name}: ${waiting.length} alerts waiting, triage capped at ${config.max_batches_per_hour}/hour. Alerts keep accumulating and the next allowed batch carries them. At this volume the pattern may be the finding; inspect the backlog.`,
        }))
      }
      lane.suppressed++
    }
    if (decision.kind !== 'ready') continue

    const { batch } = decision
    const selection = config.runner ? ['--runner', config.runner] : config.profile ? [] : ['--group', 'sm']
    const started = spawnSync('tm', [
      'run', ...selection, ...(config.profile ? ['--profile', config.profile] : []),
      '--cwd', consumer!.cwd, '--slug', `triage-${name}-${now}`, '--parent-id', batch.active_consumer,
      '--no-sidecars', '--quiet', '--prompt', composeBrief(batch, items),
    ], { encoding: 'utf8', timeout: 120_000 })
    if (started.status === 0) {
      ;(batch.is_critical ? lane.criticals : lane.batches).push(now)
      batch.is_critical ? spentCriticals++ : spentBatches++
      for (const id of batch.item_ids) claims[id] = now
      lane.expected = lane.expected.filter((id) => !batch.item_ids.includes(id))
      lane.suppressed = 0
      lane.failed = undefined
      lane.parked = undefined
      continue
    }
    const error = `${started.stderr ?? ''}${started.stdout ?? ''}`.trim() || String(started.error ?? started.status)
    const retry_count = lane.failed?.batch_id === batch.batch_id ? lane.failed.retry_count + 1 : 1
    console.error(`triage ${name}: batch ${batch.batch_id} could not start: ${error}`)
    if (retry_count <= maxRetries) {
      lane.failed = { batch_id: batch.batch_id, item_ids: batch.item_ids, is_critical: batch.is_critical, failed_at_ms: now, retry_count }
      continue
    }
    lane.failed = undefined
    lane.parked = {
      reason: `triage spawn failed ${retry_count} times in a row; not retrying until new alerts arrive: ${error.slice(0, 300)}`,
      parked_at_ms: now,
      batch_id: batch.batch_id,
      item_count: batch.item_ids.length,
    }
    await state.once(`parked:${name}:${batch.batch_id}`, (id) => tm.mail.send(batch.active_consumer, {
      from: sender,
      client_message_id: id,
      body: `[triage] ${name}: triage parked after ${retry_count} failed spawn(s), ${batch.item_ids.length} alert(s) held. Last batch \`${batch.batch_id}\`. ${lane.parked!.reason}. Held alerts remain in the inbox.`,
    }))
  }

  for (const [name, lane] of lanes) state.put(`lane:${name}`, lane)
  state.put('lanes', [...lanes.keys()])
  state.put('claims', claims)
}

export default (async ({ tm, state, args, events }) => {
  const config = parseConfig(args)
  const tick = () => pass(tm, state, config).catch((error) => console.error('triage pass failed:', error))
  await tick()
  const timer = setInterval(tick, passMs)
  try {
    for await (const _ of events) {
      // the pass is driven by time: only the cadence bound guarantees one lonely alert is never stranded.
    }
  } finally {
    clearInterval(timer)
  }
}) satisfies StandingScript

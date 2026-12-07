#!/usr/bin/env bun
import { renameSync, writeFileSync } from 'node:fs'
import { setTimeout as delay } from 'node:timers/promises'
import { parseArgs } from 'node:util'

type Row = Record<string, unknown>
type Read = (...args: string[]) => Promise<{ code: number; stdout: string }>
type Result = { code: 0 | 80; message: string }
type WatchOptions = {
  env: NodeJS.ProcessEnv
  read: Read
  now: () => number
  pause: (ms: number) => Promise<unknown>
  log: (line: string) => void
  interval: number
  waiter: string
}

const object = (value: unknown): Row | undefined =>
  value !== null && typeof value === 'object' && !Array.isArray(value) ? (value as Row) : undefined
const rows = (value: unknown): Row[] =>
  Array.isArray(value) ? value.filter((row): row is Row => object(row) !== undefined) : []
const string = (value: unknown) => typeof value === 'string' ? value : ''
const timestamp = (value: unknown) => typeof value === 'number' && Number.isFinite(value) ? value : 0
const unqualified = (ref: string) => ref.split('@', 1)[0]!
const ended = (state: string) => ['exit', 'exited', 'stopped', 'dead'].includes(state)
const firstLine = (value: unknown) => string(value).trim().split(/\r?\n/, 1)[0]!.slice(0, 300)

function json(result: Awaited<ReturnType<Read>>): unknown {
  if (result.code !== 0) return undefined
  try {
    return JSON.parse(result.stdout)
  } catch {
    return undefined
  }
}

function latestTurn(value: unknown) {
  let latest: Row | undefined
  for (const row of rows(value)) {
    if (row.started_ms == null) continue
    if (timestamp(row.started_ms) <= 0) return undefined
    if (!latest || timestamp(row.started_ms) >= timestamp(latest.started_ms)) latest = row
  }
  if (!latest) return undefined
  const started = timestamp(latest.started_ms)
  const endedAt = timestamp(latest.ended_ms)
  const newest = Math.max(endedAt, ...rows(latest.activities).map((row) => timestamp(row.ts_ms)))
  return { started, newest, closed: endedAt >= started, error: firstLine(latest.error) }
}

function newestMail(value: unknown, aliases: Set<string>, floor: number, since: number) {
  let reply: { seq: number; consumed: boolean; detail: string } | undefined
  for (const box of rows(value)) {
    for (const message of rows(box.messages)) {
      const sender = string(message.from)
      const seq = timestamp(message.seq)
      if (!sender || !aliases.has(unqualified(sender)) || !Number.isInteger(seq)) continue
      if (seq <= (reply?.seq ?? floor) || (since && timestamp(message.ts_ms) < since)) continue
      const consumed = Boolean(message.consumed)
      reply = { seq, consumed, detail: `seq ${seq} (${consumed ? 'delivered' : 'queued'})` }
    }
  }
  return reply
}

export async function watchReply(initialSession: string, options: WatchOptions): Promise<Result> {
  const { env, read, now, pause, log, interval } = options
  const quietAfter = Number(env.TM_WATCH_QUIET_SECONDS || 300) * 1000
  const quietInterval = Number(env.TM_WATCH_QUIET_INTERVAL || 60) * 1000
  const idleChild = Number(env.TM_WATCH_IDLE_CHILD_SECONDS || 600) * 1000
  const parentInterval = Number(env.TM_WATCH_PARENT_SECONDS || 30) * 1000
  const probeWindow = Math.floor(Number(env.TM_WAIT_TIMEOUT_MS || 0) / 3000)
  const openInterval = Number(env.TM_WATCH_OPEN_PROBE_SECONDS || Math.min(300, probeWindow || 300)) * 1000

  const show = async (...args: string[]) => json(await read('show', ...args))
  const writeMarker = (path: string | undefined, value = '') => {
    if (path) writeFileSync(path, value)
  }

  let session = initialSession
  let waiter = options.waiter
  let waiterOwners: string[] = []
  let waiterChecked = -Infinity
  let baseline = 0
  let replySince = 0
  let watchedParent = ''
  const rearmedAt = timestamp(Number(env.TM_WAIT_STARTED_AT_MS))
  const startedAt = rearmedAt || Math.floor(now() / 1000) * 1000
  const initial = object(await show(session))
  let watchedId = string(initial?.id) || unqualified(session)
  let watchedSlug = string(initial?.slug)
  const earlier = new Set<string>()

  async function refreshWaiter(force = false) {
    if (!waiter || (!force && now() - waiterChecked < parentInterval)) return
    waiterChecked = now()
    for (let hops = 0; hops < 8; hops++) {
      const row = object(await show(waiter))
      if (!row) return
      const successor = string(row.successor_id)
      if (!successor || successor === waiter) {
        waiterOwners = [string(row.parent_id), string(row.spawner_id)]
        return
      }
      // mailbox sequences start over when a wait moves to another session.
      waiter = successor
      baseline = 0
      replySince = startedAt
    }
  }

  const aliases = () => [session, watchedId, watchedSlug, ...earlier].filter(Boolean)
  const mail = async (since = 0) => {
    if (!waiter) return undefined
    const history = await show('mail', waiter, '--history', '--json')
    return newestMail(history, new Set(aliases().map(unqualified)), baseline, Math.max(since, replySince))
  }
  const duplicate = (detail: string): Result => ({
    code: 80,
    message: `${session} reply already reached you via mail (${detail}) before this watcher settled; no action needed`,
  })
  const received = async (since = 0) => {
    const previous = waiter
    let reply = await mail(since)
    if (!reply?.consumed) {
      await refreshWaiter(true)
      if (waiter !== previous) reply = await mail(since)
    }
    return reply?.consumed ? duplicate(reply.detail) : undefined
  }
  const turns = async () => latestTurn(await show('turns', watchedId, '--last', '3', '--json'))
  const openWait = () => read('wait', '--open', watchedId)
  const wake = (message: string): Result => ({ code: 0, message })

  await refreshWaiter()
  replySince = rearmedAt
  const initialMail = rearmedAt ? undefined : await mail()
  if (initialMail) {
    baseline = initialMail.seq
    log(`${session}'s newest mail to you before this wait is ${initialMail.detail}; this wait settles only on a newer reply (read it: tm show mail ${waiter} --history)`)
  }

  let missing = 0
  let changeKey = ''
  let changedAt = now()
  let lastActivity: number | undefined
  let openChecked = -Infinity

  for (;;) {
    await refreshWaiter()
    const result = await read('show', session)
    const row = object(json(result))
    let exitMessage = ''
    if (result.code === 20 && ++missing >= 2) {
      const direct = object(await show('record', session))
      if (ended(string(direct?.state))) exitMessage = `${session} is not in the session list; it exited and was reaped`
      missing = 0
    }
    if (result.code !== 20) missing = 0

    if (row) {
      watchedId = string(row.id) || watchedId
      watchedSlug = string(row.slug) || watchedSlug
      if (row.harness === 'shell' && !row.agent) {
        return wake(`${session} is a shell session with no agent in it; nothing there can reply. send the question to a live agent that owns the decision (its lane manager or the coordinator: tm list --all)`)
      }
      const successor = string(row.successor_id)
      if (successor && successor !== watchedId) {
        for (const alias of aliases()) earlier.add(alias)
        session = watchedId = successor
        watchedSlug = changeKey = ''
        continue
      }
      const parent = string(row.parent_id)
      if (waiter && parent && parent !== waiter && parent !== watchedParent) {
        watchedParent = parent
        const previous = waiter
        await refreshWaiter(true)
        if (waiter !== previous) {
          changeKey = ''
          continue
        }
      }
      watchedParent = parent

      const rawState = string(row.state) || 'unknown'
      let finish = timestamp(row.finished_at_ms)
      if (finish < timestamp(row.started_at_ms)) finish = 0
      const published = finish === row.finish_notified_at_ms && !row.finish_backstop ? finish : 0
      const child = waiter === parent || waiter === row.spawner_id
      const state = row.awaiting_answer && (!waiter || child) ? 'asking' : finish ? 'finished' : rawState
      const activity = Math.max(timestamp(row.last_action_ts_ms), timestamp(row.last_agent_message_ts_ms))
      const since = timestamp(row.last_state_change_ms)
      const key = `${state}:${activity}:${since}`
      const currentTime = now()
      if (key !== changeKey) {
        changeKey = key
        changedAt = currentTime
      }
      if (waiter && !child) {
        if (!ended(state) && waiterOwners.some((owner) => aliases().includes(owner))) {
          try {
            writeMarker(env.TM_WAIT_OBSERVED, `healthy parent ${watchedId} live, no new mail\n`)
          } catch {
            // observation is advisory; the wait can finish while it is recorded.
          }
        }
      } else if (lastActivity !== undefined) {
        if (activity > lastActivity) {
          writeMarker(env.TM_WAIT_PROGRESS)
        } else if (currentTime - openChecked >= openInterval) {
          openChecked = currentTime
          if ((await openWait()).code === 0) writeMarker(env.TM_WAIT_PROGRESS)
        }
      }
      lastActivity = activity

      if (ended(state)) {
        exitMessage = `${session} ended (state ${state})`
      } else if (state === 'asking') {
        return wake(`${session} is waiting on an answer from you`)
      } else if (state === 'limit_wedged') {
        const reason = firstLine(object(row.provider_limit_wedge)?.reason)
        return wake(`${session} is limit-wedged (provider quota${reason ? `: ${reason}` : ''}) and cannot reply until its reset; respawn it on another runner: tm session respawn ${session} --runner <runner>`)
      } else if (state === 'errored') {
        const delivered = await received()
        if (delivered) return delivered
        const error = (await turns())?.error
        return wake(`${session} errored${error ? `: ${error}` : ' (no reason recorded)'}; read its result with: tm show turns ${session}`)
      } else if (state === 'finished') {
        if (published) {
          const delivered = await received(published)
          if (delivered) return delivered
        }
        const exited = ended(rawState)
        // a newer turn or resume prompt supersedes a still-published finish.
        let continuing = false
        if (finish && !exited) {
          continuing = ((await turns())?.started ?? 0) > finish
          if (!continuing) {
            const prompts = await show('prompts', watchedId, '--feedback', '--json')
            continuing = rows(prompts).some((prompt) => timestamp(prompt.ts_ms) > finish)
          }
        }
        if (exited || (!continuing && (await turns())?.closed)) {
          const delivered = await received()
          if (delivered) return delivered
          const record = object(await show('record', watchedId))
          const detail = record?.finish_notice_muted ? string(record.finish_result).trim().slice(0, 4000) : ''
          return wake(`${session} finished (tm finish)${detail ? `\nresult:\n${detail}` : ''}`)
        }
        if (published) {
          const reply = await mail(published)
          if (reply?.consumed) return duplicate(reply.detail)
        }
      } else {
        const reply = await mail()
        if (reply?.consumed) return duplicate(reply.detail)
        if (reply && (await turns())?.closed) {
          const confirmed = await mail()
          if (confirmed?.consumed) return duplicate(confirmed.detail)
          if (confirmed) return wake(`${session} replied via mail (${confirmed.detail})`)
        }

        const anchor = Math.max(since, activity)
        const quietSeconds = anchor ? Math.trunc((now() - anchor) / 1000) : 0
        if (state === 'idle' && waiter && parent === waiter && quietSeconds * 1000 >= idleChild) {
          const turn = await turns()
          if (turn?.closed && now() - turn.newest >= idleChild) {
            const open = await openWait()
            if (open.code === 1 && open.stdout.trimEnd() === 'none') {
              // a wait may have just finished and woken the worker during the probe.
              const after = await turns()
              if (after?.closed && after.started === turn.started && after.newest === turn.newest) {
                return wake(`${session} (your child) has been idle for ${quietSeconds}s without mailing you or running tm finish; read its result with: tm show turns ${session}`)
              }
            }
          }
        }
      }
    }

    if (exitMessage) {
      const delivered = await received()
      if (delivered) return delivered
      const record = object(await show('record', session))
      return wake(`${exitMessage}; ${string(record?.lifecycle_cause) || 'origin unknown'}`)
    }
    const quietPause = openInterval > 0 ? Math.min(quietInterval, openInterval) : quietInterval
    await pause(now() - changedAt >= quietAfter ? quietPause : interval)
  }
}

async function main() {
  const env = process.env
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: { interval: { type: 'string' }, parent: { type: 'string' }, settle: { type: 'string' } },
  })
  const interval = Number(values.interval ?? (env.TM_WATCH_INTERVAL || 15)) * 1000
  if (!positionals.length || !Number.isFinite(interval) || interval < 0) {
    console.error('usage: agent-reply.ts <session>... [--interval s] [--parent s]')
    return 64
  }

  const controller = new AbortController()
  const cancel = () => controller.abort()
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP'] as const) process.on(signal, cancel)
  const signal = controller.signal
  const read: Read = async (...args) => {
    signal.throwIfAborted()
    const child = Bun.spawn(['tm', ...args], { stdout: 'pipe', stderr: 'ignore', signal })
    const [code, stdout] = await Promise.all([child.exited, new Response(child.stdout).text()])
    return { code, stdout }
  }

  const live = new Map<number, Promise<{ index: number; result: Result; lines: string[] }>>()
  function covers() {
    const path = env.TM_WAIT_COVERS
    if (!path || positionals.length === 1) return
    const pending = Array.from(live.keys(), (index) => `${positionals[index]}\n`).join('')
    writeFileSync(`${path}.tmp`, pending)
    renameSync(`${path}.tmp`, path)
  }
  for (const [index, session] of positionals.entries()) {
    const lines: string[] = []
    const watch = watchReply(session, {
      env, read, now: Date.now, pause: (ms) => delay(ms, undefined, { signal }), interval,
      waiter: values.parent || env.TM_WAIT_SESSION || '',
      log: positionals.length === 1 ? console.log : (line) => lines.push(line),
    })
    live.set(index, watch.then((result) => ({ index, result, lines })))
  }
  try {
    covers()
    while (live.size) {
      const { index, result, lines } = await Promise.race(live.values())
      live.delete(index)
      if (result.code === 80 && live.size) {
        covers()
        console.log(`child ${index + 1} of ${positionals.length} already reached the waiter by mail; still watching ${live.size} more`)
        continue
      }
      console.log([...lines, result.message].join('\n'))
      return result.code
    }
  } catch (error) {
    if (signal.aborted) return 143
    throw error
  } finally {
    cancel()
    await Promise.allSettled(live.values())
  }
}

if (import.meta.main) {
  try {
    process.exitCode = await main()
  } catch (error) {
    console.error(`agent-reply: ${error instanceof Error ? error.message : error}`)
    process.exitCode = error instanceof TypeError && 'code' in error && String(error.code).startsWith('ERR_PARSE_ARGS') ? 64 : 1
  }
}

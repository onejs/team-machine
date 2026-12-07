// happy-eyeballs: given several candidate daemon URLs (tailnet + lan), pick the
// one this device can actually reach right now. lets a single saved connection
// work both at home (LAN) and away (tailnet) with no host-switching — the thing
// a phone↔daemon pairing should "just do". (plans/phone-pairing.md §5)
//
// with a token, probe an authenticated API route instead of `/health` so a
// scanned QR only chooses a URL that can actually load the app.

import { recordDiagnosticEvent } from '../../../features/tm/diagnostics'

const DEFAULT_TIMEOUT_MS = 6000
const DEFAULT_ATTEMPTS = 2

export type ReachabilityProbeResult = {
  url: string
  path: '/api/version' | '/health'
  attempt: number
  ok: boolean
  durationMs: number
  status?: number
  statusText?: string
  error?: string
  timedOut?: boolean
}

export type ReachabilityResult = {
  baseUrl: string | null
  candidates: string[]
  probes: ReachabilityProbeResult[]
  machine: ReachabilityMachine | null
}

export type ReachabilityMachine = {
  machineId: string
  label: string
  role: 'coordinator' | 'participant'
  refreshedAt: number
}

export type ReachabilityCandidate = {
  url: string
  machine?: ReachabilityMachine
}

export type ReachabilityFailure =
  | { reason: 'bad_or_stale_credential'; status: 401 | 403 }
  | { reason: 'rate_limited'; status: 429 }
  | { reason: 'reachable_but_failing'; status: number; statusText?: string }
  | { reason: 'unreachable' }

// a 401/403 proves a stale credential even when a later probe reaches the
// temporary 429 lockout caused by that same credential.
export function classifyReachabilityFailure(
  probes: readonly Pick<ReachabilityProbeResult, 'ok' | 'status' | 'statusText'>[],
): ReachabilityFailure {
  const failures = probes.filter((probe) => !probe.ok)
  const credential = failures.find((probe) => probe.status === 401 || probe.status === 403)
  if (credential?.status === 401 || credential?.status === 403) {
    return { reason: 'bad_or_stale_credential', status: credential.status }
  }

  const rateLimited = failures.find((probe) => probe.status === 429)
  if (rateLimited) return { reason: 'rate_limited', status: 429 }

  const response = failures.find((probe) => probe.status !== undefined)
  if (response?.status !== undefined) {
    return {
      reason: 'reachable_but_failing',
      status: response.status,
      statusText: response.statusText,
    }
  }

  return { reason: 'unreachable' }
}

function normalizeBaseUrls(baseUrls: readonly (string | ReachabilityCandidate)[]) {
  return baseUrls
    .map((candidate) => ({
      url: (typeof candidate === 'string' ? candidate : candidate.url)
        .trim()
        .replace(/\/+$/, ''),
      machine: typeof candidate === 'string' ? undefined : candidate.machine,
    }))
    .filter((candidate) => candidate.url)
}

function compareCandidates(a: ReachabilityCandidate, b: ReachabilityCandidate): number {
  if (!a.machine || !b.machine) return a.machine ? -1 : b.machine ? 1 : 0
  if (a.machine.role !== b.machine.role) {
    return a.machine.role === 'coordinator' ? -1 : 1
  }
  return b.machine.refreshedAt - a.machine.refreshedAt
}

function describeError(err: unknown) {
  if (err instanceof Error) {
    return err.message || err.name
  }
  return String(err)
}

async function probe(
  candidate: ReachabilityCandidate,
  timeoutMs: number,
  attempt: number,
  token?: string,
  pin?: string
): Promise<ReachabilityProbeResult> {
  const controller = new AbortController()
  const root = candidate.url
  // probe the authed route whenever we hold any credential (bearer or tunnel
  // PIN) — `/health` is open but doesn't prove the credential actually works.
  const path = token || pin ? '/api/version' : '/health'
  let timedOut = false
  const started = Date.now()
  const timer = setTimeout(() => {
    timedOut = true
    controller.abort()
  }, timeoutMs)
  const headers: Record<string, string> = {
    accept: 'application/json',
    'x-team-machine-client': 'mobile-connect',
  }
  if (token) headers.authorization = `Bearer ${token}`
  // the Cloudflare-tunnel proxy authorizes the PIN, then injects the daemon's
  // own bearer — so a tunnel probe needs only the PIN header.
  if (pin) headers['x-team-machine-pin'] = pin
  try {
    const res = await fetch(`${root}${path}`, {
      method: 'GET',
      headers,
      signal: controller.signal,
    })
    const probeRes: ReachabilityProbeResult = {
      url: root,
      path,
      attempt,
      ok: res.ok,
      durationMs: Date.now() - started,
      status: res.status,
      statusText: res.statusText || undefined,
    }
    recordDiagnosticEvent('reachability.probe', {
      url: root,
      path,
      attempt,
      ok: probeRes.ok,
      durationMs: probeRes.durationMs,
      status: probeRes.status,
      statusText: probeRes.statusText,
      role: candidate.machine?.role,
      machineId: candidate.machine?.machineId,
      label: candidate.machine?.label,
    })
    return probeRes
  } catch (err) {
    const errorMsg = timedOut ? `timed out after ${timeoutMs}ms` : describeError(err)
    const probeRes: ReachabilityProbeResult = {
      url: root,
      path,
      attempt,
      ok: false,
      durationMs: Date.now() - started,
      error: errorMsg,
      timedOut,
    }
    recordDiagnosticEvent('reachability.probe', {
      url: root,
      path,
      attempt,
      ok: false,
      durationMs: probeRes.durationMs,
      error: errorMsg,
      timedOut,
      role: candidate.machine?.role,
      machineId: candidate.machine?.machineId,
      label: candidate.machine?.label,
    })
    return probeRes
  } finally {
    clearTimeout(timer)
  }
}

function probeCandidates(
  candidates: ReachabilityCandidate[],
  timeoutMs: number,
  attempt: number,
  token?: string,
  pin?: string
): Promise<{
  winner: ReachabilityCandidate | null
  probes: ReachabilityProbeResult[]
}> {
  const ranked = candidates.slice().sort(compareCandidates)
  return new Promise((resolve) => {
    const answers: Array<ReachabilityProbeResult | null> = new Array(ranked.length).fill(null)
    let settled = false
    for (const [index, candidate] of ranked.entries()) {
      void probe(candidate, timeoutMs, attempt, token, pin).then((result) => {
        if (settled) return
        answers[index] = result
        const winnerIndex = answers.findIndex((answer) => answer?.ok)
        if (winnerIndex >= 0 && answers.slice(0, winnerIndex).every((answer) => answer !== null)) {
          settled = true
          const winner = ranked[winnerIndex] ?? null
          recordDiagnosticEvent('reachability.winner', {
            winnerUrl: winner?.url ?? null,
            winnerRole: winner?.machine?.role ?? null,
            winnerLabel: winner?.machine?.label ?? null,
            candidatesCount: ranked.length,
            attempt,
          })
          resolve({
            winner,
            probes: answers.filter((answer): answer is ReachabilityProbeResult => answer !== null),
          })
          return
        }
        if (answers.every((answer) => answer !== null)) {
          settled = true
          recordDiagnosticEvent('reachability.winner', {
            winnerUrl: null,
            winnerRole: null,
            winnerLabel: null,
            candidatesCount: ranked.length,
            attempt,
          })
          resolve({
            winner: null,
            probes: answers as ReachabilityProbeResult[],
          })
        }
      })
    }
  })
}

// launch every candidate in parallel. a successful candidate is kept once every
// higher-ranked candidate has failed, so a fast participant cannot hide a slower
// coordinator. resolves to null only if every candidate fails in every attempt.
// the second attempt is intentional: on iOS the first LAN request can lose the
// race to the local-network prompt.
export async function resolveReachableBaseUrlDetailed(
  baseUrls: readonly (string | ReachabilityCandidate)[],
  timeoutMs: number = DEFAULT_TIMEOUT_MS,
  token?: string,
  attempts: number = DEFAULT_ATTEMPTS,
  pin?: string
): Promise<ReachabilityResult> {
  const candidateInputs = normalizeBaseUrls(baseUrls)
  const candidates = candidateInputs.map((candidate) => candidate.url)
  const probes: ReachabilityProbeResult[] = []
  if (candidates.length === 0) return { baseUrl: null, candidates, probes, machine: null }

  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    const result = await probeCandidates(candidateInputs, timeoutMs, attempt, token, pin)
    probes.push(...result.probes)
    if (result.winner) {
      return {
        baseUrl: result.winner.url,
        candidates,
        probes,
        machine: result.winner.machine ?? null,
      }
    }
  }

  return { baseUrl: null, candidates, probes, machine: null }
}

export async function resolveReachableBaseUrl(
  baseUrls: string[],
  timeoutMs: number = DEFAULT_TIMEOUT_MS,
  token?: string,
  pin?: string
): Promise<string | null> {
  const result = await resolveReachableBaseUrlDetailed(
    baseUrls,
    timeoutMs,
    token,
    DEFAULT_ATTEMPTS,
    pin
  )
  return result.baseUrl
}

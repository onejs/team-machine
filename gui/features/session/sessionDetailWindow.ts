import { useEffect } from 'react'
import type { SessionRow } from '../tm/zeroSchema'
import { deepEqual } from '../tm/storeModel'
import { IS_MOBILE } from '../tm/platform'
import { deferWhileScrolling } from '../tm/zero/scrollUpdates'

type WindowClock = {
  now: () => number
  schedule: (callback: () => void, delay: number) => ReturnType<typeof setTimeout>
  cancel: (timer: ReturnType<typeof setTimeout>) => void
}

// browsers refuse timers called as another object's method
const clock: WindowClock = {
  now: () => Date.now(),
  schedule: (callback, delay) => setTimeout(callback, delay),
  cancel: (timer) => clearTimeout(timer),
}

// one retained set, rather than a ttl for every overlapping scroll query.
export class SessionDetailWindow {
  private owners = new Map<symbol, readonly string[]>()
  private expires = new Map<string, number>()
  private listeners = new Set<() => void>()
  private timer: ReturnType<typeof setTimeout> | undefined
  private ids: string[] = []
  private details = new Map<string, SessionRow>()
  private detailRows: readonly SessionRow[] = []
  private detailListeners = new Set<() => void>()
  private detailsPending = false

  constructor(
    private graceMs = 10_000,
    private time = clock,
    // phone rows render runner_schema/launch_receipt (static after launch) and
    // never show activity_status or last_action. When false, initial detail
    // arrival still populates all fields, but later activity-only churn does
    // not wake the board; desktop rows and composers read both.
    private publishHotActivity = true,
  ) {}

  getSnapshot = () => this.ids
  getDetailsSnapshot = () => this.detailRows

  subscribeDetails = (listener: () => void) => {
    this.detailListeners.add(listener)
    return () => { this.detailListeners.delete(listener) }
  }

  setDetail(id: string, row: SessionRow | undefined) {
    // an expired query may finish before react unmounts its subscriber.
    if (!this.expires.has(id)) return
    const previous = this.details.get(id)
    if (previous === row) return
    if (
      previous !== undefined &&
      row !== undefined &&
      deepEqual(previous.runner_schema, row.runner_schema) &&
      deepEqual(previous.launch_receipt, row.launch_receipt) &&
      deepEqual(previous.agent_commands, row.agent_commands) &&
      (!this.publishHotActivity ||
        (previous.activity_status === row.activity_status &&
          previous.last_action === row.last_action))
    ) return
    if (row) this.details.set(id, row)
    else this.details.delete(id)
    this.publishDetails()
  }

  private publishDetails() {
    if (this.detailsPending) return
    this.detailsPending = true
    // one Zero transaction can deliver many point queries. publish their rows
    // together rather than rebuilding the overview once for every listener.
    queueMicrotask(() => {
      if (deferWhileScrolling(this.flushDetails)) return
      this.flushDetails()
    })
  }

  private flushDetails = () => {
    this.detailsPending = false
    this.detailRows = Array.from(this.details.values())
    for (const listener of this.detailListeners) listener()
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => { this.listeners.delete(listener) }
  }

  setOwner(owner: symbol, ids: readonly string[]) {
    const previous = this.owners.get(owner)
    // scroll events arrive per pixel; membership changes only at row edges.
    // leave the retained set and its existing expiry timer alone in between.
    if (
      ids.length === 0
        ? !previous
        : previous?.length === ids.length && ids.every((id, index) => id === previous[index])
    ) return
    if (ids.length) this.owners.set(owner, ids)
    else this.owners.delete(owner)
    const active = new Set(Array.from(this.owners.values()).flat())
    const now = this.time.now()
    for (const [id, expiry] of this.expires) {
      if (active.has(id)) this.expires.set(id, Infinity)
      else if (expiry === Infinity) this.expires.set(id, now + this.graceMs)
    }
    for (const id of active) this.expires.set(id, Infinity)
    this.refresh()
  }

  private refresh = () => {
    if (this.timer !== undefined) this.time.cancel(this.timer)
    this.timer = undefined
    const now = this.time.now()
    let nextExpiry = Infinity
    for (const [id, expiry] of this.expires) {
      if (expiry <= now) {
        this.expires.delete(id)
        if (this.details.delete(id)) this.publishDetails()
      } else nextExpiry = Math.min(nextExpiry, expiry)
    }
    const next = Array.from(this.expires.keys()).sort()
    if (next.length !== this.ids.length || next.some((id, index) => id !== this.ids[index])) {
      this.ids = next
      for (const listener of this.listeners) listener()
    }
    if (nextExpiry !== Infinity) {
      this.timer = this.time.schedule(this.refresh, nextExpiry - now)
    }
  }
}

export const sessionDetailWindow = new SessionDetailWindow(4_000, clock, !IS_MOBILE)

// hold full detail for a session a surface shows outside any scrolled list.
export function useRetainSessionDetail(sessionId: string | undefined) {
  useEffect(() => {
    if (!sessionId) return
    const owner = Symbol('session-detail')
    sessionDetailWindow.setOwner(owner, [sessionId])
    return () => sessionDetailWindow.setOwner(owner, [])
  }, [sessionId])
}

import { One } from 'one'
import { useEffect, useSyncExternalStore, type ReactNode } from 'react'
import { Alert } from './alert'
import { reloadApp } from './reloadApp'
import { dismissKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { recordToDeviceLog } from '~/features/tm/deviceLog'
import { whenLaunchSplashHidden } from '~/features/tm/launchSplash'
import { FIXTURE_ONLY } from '~/features/tm/storeConfig'
import { OtaWhatsNewSheet } from '~/interface/tm/mobile/OtaWhatsNewSheet'
import { getLastSeenCommit, setLastSeenCommit } from './otaLastSeen.native'
import { buildCommit, buildReleaseNotes } from './ota-build-metadata'
import { fetchRecentReleaseNotes, fetchReleaseNotesChain } from './otaReleaseNotes.native'
import { runOtaCheck, type RunOtaCheckOutcome } from './ota-update-orchestrator'
import {
  loadChangelogNotes,
  resolveWhatsNew,
  sliceBuildReleaseNotes,
  type ReleaseNote,
} from './ota-whats-new'

// checks on launch and on foreground (debounced) and never interrupts: an
// available update puts a dot on the home logo, whose menu offers Update and
// Reload. that tap downloads and reloads in session.

const APP_ACTIVE_DEBOUNCE_MS = 5000
let lastRunAt = 0
let inflight: Promise<RunOtaCheckOutcome> | null = null

export type OtaUpdateState = 'none' | 'available' | 'updating'
let updateState: OtaUpdateState = 'none'
const listeners = new Set<() => void>()
function setUpdateState(next: OtaUpdateState) {
  if (updateState === next) return
  updateState = next
  for (const listener of listeners) listener()
}
function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
export function useOtaUpdateState(): OtaUpdateState {
  return useSyncExternalStore(subscribe, () => updateState)
}

const log = (name: string, details?: Record<string, unknown>) =>
  recordToDeviceLog({
    tsMs: Date.now(),
    name: `ota.${name}`,
    details: { runningCommit: runningCommit(), runtime: One.Updates.runtimeVersion, ...details },
  })

async function applyUpdate(): Promise<'staged' | void> {
  setUpdateState('updating')
  const wasStaged = One.Updates.getStaged() !== null
  const ready = wasStaged || (await One.Updates.fetch()).type === 'fetched'
  log('downloaded', { wasStaged, ready, stagedCommit: One.Updates.getStaged()?.metadata.gitCommit })
  if (!ready) throw new Error('the update was withdrawn before it downloaded')
  // a reload tears down the native bridge while the JS thread can still hold
  // queued UI commands; that use-after-free SIGSEGVs in
  // Scheduler::uiManagerDidDispatchCommand (TestFlight build 110). draining the
  // keyboard and one frame shrinks the race window before the native reload.
  dismissKeyboard()
  await new Promise((resolve) => requestAnimationFrame(() => resolve(undefined)))
  log('reload')
  try {
    await reloadApp()
  } catch (error) {
    if (One.Updates.getStaged() === null) throw error
    return 'staged'
  }
}

async function runCheck(manual: boolean): Promise<RunOtaCheckOutcome> {
  lastRunAt = Date.now()
  log('check-start', { manual })
  const outcome = await runOtaCheck({
    isEnabled: true,
    checkForUpdate: async () => {
      const staged = One.Updates.getStaged() !== null
      const isAvailable = staged || (await One.Updates.check()).type === 'available'
      log('check-result', { staged, isAvailable })
      return { isAvailable }
    },
    applyUpdate: manual ? applyUpdate : undefined,
    logError: (err) => {
      log('error', { message: String(err) })
      console.warn('[ota] update check failed', err)
    },
  })
  log('check-done', { outcome })
  if (outcome === 'available') setUpdateState('available')
  else if (outcome === 'no-update' || outcome === 'staged') setUpdateState('none')
  else if (outcome === 'error' && updateState === 'updating') setUpdateState('available')
  return outcome
}

// the automatic check marks an update available; a manual call (the logo menu,
// the Settings button) downloads and reloads into what it finds. dev builds stay
// on Metro and fast refresh.
export async function triggerOtaCheck(opts?: { manual?: boolean }): Promise<RunOtaCheckOutcome> {
  if (FIXTURE_ONLY || __DEV__ || !One.Updates.isEnabled) return 'skipped-disabled'
  const running = inflight
  if (running) {
    const prior = await running
    // an automatic check, or a second tap while the first runs, settles on it
    if (!opts?.manual || inflight !== null) return prior
  }
  inflight = runCheck(opts?.manual === true).finally(() => {
    inflight = null
  })
  return inflight
}

function otaCommit(): string | null {
  const commit = One.Updates.manifest?.metadata.gitCommit
  return typeof commit === 'string' ? commit : null
}

function runningCommit(): string | null {
  return otaCommit() ?? buildCommit
}

export type OtaChangelogOutcome = 'shown' | 'empty' | 'error'

type WhatsNewView = {
  notes: readonly ReleaseNote[]
  commit: string
  ack: boolean
}

let whatsNewView: WhatsNewView | null = null
let cachedNotes: { notes: readonly ReleaseNote[]; commit: string } | null = null
const whatsNewListeners = new Set<() => void>()

function emitWhatsNew() {
  for (const listener of whatsNewListeners) listener()
}

function setWhatsNewView(next: WhatsNewView | null) {
  whatsNewView = next
  if (next) cachedNotes = { notes: next.notes, commit: next.commit }
  emitWhatsNew()
}

function subscribeWhatsNew(listener: () => void) {
  whatsNewListeners.add(listener)
  return () => {
    whatsNewListeners.delete(listener)
  }
}

function changelogBuildNotes() {
  const commit = runningCommit()
  const buildNotes = buildReleaseNotes
  if (!buildNotes || !commit || commit !== buildCommit) return undefined
  const runtimeVersion = One.Updates.runtimeVersion ?? ''
  return (from: string, to: string) =>
    sliceBuildReleaseNotes(buildNotes, from, to, {
      appVersion: One.AppInfo.version,
      runtimeVersion,
    })
}

async function loadOpenChangelogNotes(): Promise<readonly ReleaseNote[]> {
  const commit = runningCommit()
  const appliedCommit = otaCommit()
  const runtimeVersion = One.Updates.runtimeVersion ?? ''
  return loadChangelogNotes({
    runningCommit: commit,
    readBuildNotes: changelogBuildNotes(),
    fetchNotes: appliedCommit
      ? (to) => fetchRecentReleaseNotes('ios', runtimeVersion, to)
      : undefined,
    logError: (err) => console.warn('[ota] changelog failed', err),
  })
}

export async function openOtaChangelog(): Promise<OtaChangelogOutcome> {
  if (whatsNewView) return 'shown'
  if (cachedNotes && cachedNotes.notes.length > 0) {
    setWhatsNewView({ ...cachedNotes, ack: false })
    return 'shown'
  }
  try {
    const notes = await loadOpenChangelogNotes()
    if (notes.length === 0) return 'empty'
    const commit = runningCommit() ?? notes[0].gitCommit
    setWhatsNewView({ notes, commit, ack: false })
    return 'shown'
  } catch {
    return 'error'
  }
}

export async function presentOtaChangelog(): Promise<void> {
  const outcome = await openOtaChangelog()
  if (outcome === 'empty') {
    Alert.alert('No changelog for this build.')
  } else if (outcome === 'error') {
    Alert.alert('Couldn’t load changelog', 'Check your connection and try again.')
  }
}

const readWhatsNew = () => whatsNewView
export const useWhatsNewOpen = () => useSyncExternalStore(subscribeWhatsNew, readWhatsNew) !== null

export function useOtaUpdateNotification(): ReactNode {
  const shown = useSyncExternalStore(subscribeWhatsNew, readWhatsNew)

  useEffect(() => {
    if (FIXTURE_ONLY) return
    const appliedCommit = otaCommit()
    const commit = appliedCommit ?? buildCommit
    const runtimeVersion = One.Updates.runtimeVersion ?? ''
    recordToDeviceLog({
      tsMs: Date.now(),
      name: 'ota.launch',
      details: {
        runningCommit: commit,
        updateId: One.Updates.manifest?.id ?? null,
        runtime: One.Updates.runtimeVersion,
        enabled: One.Updates.isEnabled,
      },
    })
    // check on cold launch…
    void triggerOtaCheck()
    // …and when the app returns to the foreground (debounced so a quick
    // background/foreground flicker doesn't double-fire).
    const unsubscribe = One.AppState.subscribe((state) => {
      if (state !== 'active') return
      if (Date.now() - lastRunAt < APP_ACTIVE_DEBOUNCE_MS) return
      void triggerOtaCheck()
    })

    const buildNotes = buildReleaseNotes
    let mounted = true
    void (async () => {
      // give the first native tab mount a frame before presenting the automatic sheet.
      await whenLaunchSplashHidden()
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
      if (!mounted) return
      const outcome = await resolveWhatsNew({
        runningCommit: commit,
        getLastSeen: getLastSeenCommit,
        setLastSeen: setLastSeenCommit,
        readBuildNotes: buildNotes && commit === buildCommit
          ? (from, to) => sliceBuildReleaseNotes(buildNotes, from, to, {
            appVersion: One.AppInfo.version,
            runtimeVersion,
          })
          : undefined,
        fetchNotes: appliedCommit
          ? (from, to) => fetchReleaseNotesChain('ios', runtimeVersion, from, to)
          : undefined,
        logError: (err) => console.warn('[ota] whats-new failed', err),
      })
      if (!mounted || outcome.kind !== 'show') return
      if (whatsNewView) {
        cachedNotes = { notes: outcome.notes, commit: outcome.commit }
        if (!whatsNewView.ack) {
          whatsNewView = { ...whatsNewView, ack: true, commit: outcome.commit }
          emitWhatsNew()
        }
        return
      }
      setWhatsNewView({ notes: outcome.notes, commit: outcome.commit, ack: true })
    })()

    return () => {
      mounted = false
      unsubscribe()
    }
  }, [])

  return (
    <OtaWhatsNewSheet
      notes={shown?.notes ?? null}
      onClose={() => {
        const current = whatsNewView
        if (!current) return
        if (current.ack) void setLastSeenCommit(current.commit)
        setWhatsNewView(null)
      }}
    />
  )
}

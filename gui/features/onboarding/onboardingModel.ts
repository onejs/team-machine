import { useEffect } from 'react'
import { uiState } from '~/interface/tm/uiState'
import type { ProviderSetupRow } from '~/features/tm/fleetPolicy'

export type OnboardingStepId = 'agents' | 'folder' | 'phone' | 'start'
export type ProviderSetupState = 'ready' | 'signIn' | 'install' | 'unavailable'
export type OnboardingStart = false | 'auto' | 'manual'

export const ONBOARDING_STEPS: readonly OnboardingStepId[] = ['agents', 'folder', 'phone', 'start']
export const HOME_FOLDER = '~'
// wait briefly before persisting an auto-latch so a transient empty frame never sticks
export const ONBOARDING_LATCH_SETTLE_MS = 1_500

const isBoolean = (stored: unknown): stored is boolean => typeof stored === 'boolean'
// legacy `true` from earlier builds normalizes to `'auto'` so populated machines self-heal
const isOnboardingStart = (stored: unknown): stored is boolean | OnboardingStart =>
  typeof stored === 'boolean' || stored === 'auto' || stored === 'manual'
const completed = uiState<boolean>('onboardingCompleted', false, isBoolean)
const started = uiState<boolean | OnboardingStart>('onboardingStarted', false, isOnboardingStart)
const useCompleted = completed.use
const useStarted = started.use

const normalizeStart = (value: boolean | OnboardingStart): OnboardingStart =>
  value === true ? 'auto' : value

export const completeOnboarding = () => {
  started.set(false)
  completed.set(true)
}

export const reopenOnboarding = () => {
  completed.set(false)
  started.set('manual')
}

export function isOnboardingReady(input: {
  connectionStatus: string
  syncConnected: boolean
  scopeWarning?: string
  loaded: boolean
  hasParticipantScope?: () => boolean
  isEmpty: boolean
}): { live: boolean; loaded: boolean } {
  // degraded participant routes ("Connected to X only, not the fleet") never prove a machine is fresh
  const scopeRestricted = Boolean(input.scopeWarning) || (
    input.isEmpty &&
    input.connectionStatus === 'live' &&
    Boolean(input.hasParticipantScope?.())
  )
  return {
    live: input.connectionStatus === 'live' && input.syncConnected && !scopeRestricted,
    loaded: input.loaded,
  }
}

export function resolveOnboardingAction(input: {
  started: boolean | OnboardingStart
  completed: boolean
  live: boolean
  loaded: boolean
  sessionIds: readonly string[]
  workspaces: number
}): { show: boolean; shouldLatch: boolean; shouldClear: boolean } {
  const mode = normalizeStart(input.started)
  if (mode === 'manual') return { show: true, shouldLatch: false, shouldClear: false }
  if (input.completed) return { show: false, shouldLatch: false, shouldClear: mode !== false }
  if (!input.live || !input.loaded) {
    return { show: mode === 'auto', shouldLatch: false, shouldClear: false }
  }
  if (input.workspaces > 0 || input.sessionIds.length > 0) {
    return { show: false, shouldLatch: false, shouldClear: mode === 'auto' }
  }
  return { show: true, shouldLatch: mode === false, shouldClear: false }
}

// a machine with no chats and no workspaces has never been used from any app,
// so every surface connected to it starts on the flow until the device finishes it.
// counts only mean something once the full, un-degraded sync has delivered them.
export function useOnboarding(machine: {
  live: boolean
  loaded: boolean
  sessions: readonly { id: string }[]
  workspaces: number
}) {
  const isStarted = useStarted()
  const isCompleted = useCompleted()
  const action = resolveOnboardingAction({
    started: isStarted,
    completed: isCompleted,
    live: machine.live,
    loaded: machine.loaded,
    sessionIds: machine.sessions.map((session) => session.id),
    workspaces: machine.workspaces,
  })
  useEffect(() => {
    if (action.shouldClear) {
      started.set(false)
      return
    }
    if (!action.shouldLatch) return
    const timer = setTimeout(() => {
      if (!completed.get() && normalizeStart(started.get()) === false) {
        started.set('auto')
      }
    }, ONBOARDING_LATCH_SETTLE_MS)
    return () => clearTimeout(timer)
  }, [action.shouldClear, action.shouldLatch])
  return action.show
}

export const ONBOARDING_COPY = {
  agents: {
    title: 'Set up your agents',
    lead: (machine: string | undefined) => `Team Machine runs the coding agents on ${machine || 'this machine'}. Sign in to at least one.`,
  },
  folder: { title: 'Pick a folder for your first chat', lead: 'Every chat can start in its own folder.' },
  start: {
    title: 'What should we work on?',
    lead: (folder: string, provider: string | undefined) =>
      `Your first chat starts in ${folder}${provider ? ` with ${provider}` : ''}. Tell it what to do and send.`,
  },
} as const

export function folderLabel(path: string) {
  const trimmed = path.replace(/\/+$/, '')
  if (!trimmed || trimmed === HOME_FOLDER) return 'Home'
  return trimmed.slice(trimmed.lastIndexOf('/') + 1) || trimmed
}

// home first, then the machine's recent folders
export const folderOptions = (recentFolders: readonly string[]) =>
  [HOME_FOLDER, ...recentFolders.filter((path) => path !== HOME_FOLDER)]

export function providerSetupState(provider: ProviderSetupRow): ProviderSetupState {
  if (provider.installed && provider.signed_in === true) return 'ready'
  if (provider.installed) return 'signIn'
  return provider.can_install ? 'install' : 'unavailable'
}

// providers worth showing: installed ones and ones this machine can install
export function setupProviders(providers: readonly ProviderSetupRow[]) {
  return providers.filter((provider) => providerSetupState(provider) !== 'unavailable')
}

export const readyProviderIds = (providers: readonly ProviderSetupRow[]) =>
  providers.filter((provider) => providerSetupState(provider) === 'ready').map((provider) => provider.id)

export const anyProviderReady = (providers: readonly ProviderSetupRow[]) => readyProviderIds(providers).length > 0

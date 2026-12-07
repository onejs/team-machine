import { hasTerminal } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { uiState } from '~/interface/tm/uiState'

export type SessionMainSurface = 'chat' | 'terminal'

export const MAIN_SURFACE_OPTIONS: readonly { id: SessionMainSurface; label: string }[] = [
  { id: 'chat', label: 'Chat' },
  { id: 'terminal', label: 'Terminal' },
]

const MAX_REMEMBERED = 200

const isSurface = (stored: unknown): stored is SessionMainSurface => stored === 'chat' || stored === 'terminal'

// where a chat opens until the person picks a surface for it.
const defaultSurface = uiState<SessionMainSurface>('defaultMainSurface', 'chat', isSurface)

// the chats the person switched by hand, newest last.
const chosenSurfaces = uiState<[string, SessionMainSurface][]>(
  'mainSurfaceChoices',
  [],
  (stored): stored is [string, SessionMainSurface][] =>
    Array.isArray(stored) &&
    stored.every((entry) => Array.isArray(entry) && typeof entry[0] === 'string' && isSurface(entry[1])),
)

export const setDefaultMainSurface = defaultSurface.set
export const useDefaultMainSurface = defaultSurface.use

export function setMainSurfacePref(sessionId: string, surface: SessionMainSurface) {
  const others = chosenSurfaces.get().filter(([id]) => id !== sessionId)
  chosenSurfaces.set([...others, [sessionId, surface] as [string, SessionMainSurface]].slice(-MAX_REMEMBERED))
}

export function useMainSurfacePref(sessionId: string | undefined): SessionMainSurface {
  const fallback = defaultSurface.use()
  const chosen = chosenSurfaces.use()
  return chosen.find(([id]) => id === sessionId)?.[1] ?? fallback
}

// the chat's terminal button; a closed or ACP session has no terminal to show
export function useTerminalToggle(session: SessionRow) {
  const shown = useMainSurfacePref(session.id) === 'terminal'
  if (!hasTerminal(session)) return null
  return { shown, toggle: () => setMainSurfacePref(session.id, shown ? 'chat' : 'terminal') }
}

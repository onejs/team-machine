import { One, style } from 'one'
import * as UI from 'one/ui'
import { createContext, memo, useCallback, useContext, useMemo, type ReactNode } from 'react'
import { column } from '~/interface/layout'
import { Alert } from '~/interface/platform/alert'
import { useTeamMachineCommands } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { OverviewCard } from './overviewModel'

export type AgentPauseCard = Pick<OverviewCard, 'sessionId' | 'title'> & { session: SessionRow }

const pauseButton = style(column, { position: 'relative', alignItems: 'center', justifyContent: 'center', '--one-hit-slop': 12 })

export type AgentPauseControl = { paused: boolean; toggle: () => void }

type TogglePause = (sessionId: string, label: string, paused: boolean) => void
const AgentPauseContext = createContext<{
  cards: ReadonlyMap<string, AgentPauseCard>
  toggle: TogglePause
} | null>(null)

// the pause or play control for one live session row.
export function useAgentPauseControl(sessionId: string, row?: AgentPauseCard): AgentPauseControl | undefined {
  const context = useContext(AgentPauseContext)
  const registered = context?.cards.get(sessionId)
  const card = registered && (row ?? registered)
  const paused = card?.session.paused === true
  const title = card?.title
  const live = card && card.session.state !== 'exited' && !card.session.exited_at_ms
  const toggle = context?.toggle
  return useMemo(
    () => live && toggle && title !== undefined
      ? { paused, toggle: () => toggle(sessionId, title, !paused) }
      : undefined,
    [live, paused, sessionId, title, toggle],
  )
}

// every live session pauses in place: the session stays up and its row keeps
// the play control, while the daemon holds what would reach it. an agent's
// pause is keyed by the agent, so a relaunch stays paused too.
export const AgentPauseProvider = memo(function AgentPauseProvider({ cards, children }: { cards: readonly AgentPauseCard[]; children: ReactNode }) {
  const { pauseSession, sendToSession } = useTeamMachineCommands()

  const apply = useCallback(
    (sessionId: string, label: string, paused: boolean, compact = false) => {
      void One.Haptics.selection()
      const work = compact
        ? sendToSession(sessionId, '/compact').then(() => pauseSession(sessionId, 'pause'))
        : pauseSession(sessionId, paused ? 'pause' : 'resume')
      work.catch((error: unknown) => {
        Alert.alert(
          paused ? `Couldn't pause ${label}` : `Couldn't resume ${label}`,
          error instanceof Error ? error.message : String(error),
        )
      })
    },
    [pauseSession, sendToSession],
  )

  const toggle = useCallback(
    (sessionId: string, label: string, paused: boolean) => {
      // every pause explains itself first: it holds input, it never stops
      // the agent. resuming needs no confirmation.
      if (!paused) {
        apply(sessionId, label, false)
        return
      }
      Alert.alert(`Pause ${label}?`, 'The agent keeps running and still gets your messages, but nothing automated reaches it until you resume it.', [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Pause', onPress: () => apply(sessionId, label, true) },
        { text: 'Pause and compact', onPress: () => apply(sessionId, label, true, true) },
      ])
    },
    [apply],
  )

  const value = useMemo(
    () => ({ cards: new Map(cards.map((card) => [card.sessionId, card])), toggle }),
    [cards, toggle],
  )
  return <AgentPauseContext.Provider value={value}>{children}</AgentPauseContext.Provider>
})

export function AgentPauseButton({ sessionId, title, control }: { sessionId: string; title: string; control: AgentPauseControl }) {
  return (
    <UI.Button
      {...pauseButton}
      data-testid={`overview-agent-pause:${sessionId}`}
      aria-label={control.paused ? `Resume ${title}` : `Pause ${title}`}
      onClick={control.toggle}
    >
      {control.paused ? <PlayGlyph size={16} color="#34c759" /> : <PauseGlyph size={13} color="var(--color9)" />}
    </UI.Button>
  )
}

// flat, filled pause and play marks.
export function PauseGlyph({ size, color }: { size: number; color: string }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" style={{ color }} aria-hidden>
      <rect x="5" y="3.5" width="5" height="17" rx="1.5" fill="currentColor" />
      <rect x="14" y="3.5" width="5" height="17" rx="1.5" fill="currentColor" />
    </svg>
  )
}

export function PlayGlyph({ size, color }: { size: number; color: string }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" style={{ color }} aria-hidden>
      <path d="M7 4.6c0-1.1 1.2-1.8 2.2-1.2l11.1 7.4c.9.6.9 1.9 0 2.4L9.2 20.6C8.2 21.2 7 20.5 7 19.4z" fill="currentColor" />
    </svg>
  )
}

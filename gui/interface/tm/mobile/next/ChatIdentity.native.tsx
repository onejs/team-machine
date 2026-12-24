import { One, style, useWindowSize } from 'one'
import { Gestures, useGesture } from 'one/gestures'
import { Values, useValue } from 'one/values'
import { memo, useCallback, useMemo, useRef, useState, type ReactNode } from 'react'
import { useTeamMachineMachineRowsSelector, useTeamMachineSessions } from '~/features/tm/store'
import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import { column } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { Portal } from '~/interface/platform/overlayPortals'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { compactMachineLabels } from '../../overviewModel'
import { useStableCallback } from '../../useStableCallback'
import { ChatHeaderMetaChip } from '../ChatHeaderMetaChip'
import { SESSION_TITLE_LINES_HEIGHT, SessionTitleMenu, type SessionMenuContent } from '../SessionTitleMenu'
import { AgentInfoCard, type InfoCardOrigin, type InfoCardPull } from './AgentInfoCard'
import { ChatHeaderGlass } from './ChatHeaderGlass'

// what surrounds the title's lines inside the capsule
const CAPSULE_CHROME = 13
const CAPSULE_RADIUS = 14

export const chatIdentityHeight = (hasBranch: boolean) =>
  CAPSULE_CHROME + (hasBranch ? SESSION_TITLE_LINES_HEIGHT.withBranch : SESSION_TITLE_LINES_HEIGHT.withoutBranch)

// a chat's title, branch and machine chip, centered at the top of its column. a tap
// grows the agent info card out of the capsule, and pulling the capsule down grows it
// under the finger.
export function useChatIdentity({
  session,
  launchId,
  menu,
  branchLabel,
  onOpenDiff,
  onOpenSession,
  active,
  top,
  left,
  width,
  bottom,
}: {
  session: SessionRow | undefined
  launchId: string
  menu: SessionMenuContent
  branchLabel: string
  onOpenDiff: () => void
  onOpenSession: (id: string) => void
  active: boolean
  // the capsule's top and its column's edges in the window
  top: number
  left: number
  width: number
  bottom: number
}) {
  const window = useWindowSize()
  const skinId = useAppSkinId()
  const hardwareSkin = skinId === 'hardware' || skinId === 'chrome'
  const retro = skinId === 'retro'
  const chip = useMemo(
    () => session ? <ChatHeaderMetaChip session={session} title={menu.title} bare={hardwareSkin} /> : undefined,
    [hardwareSkin, menu.title, session],
  )
  const capsuleRef = useRef<HTMLDivElement>(null)
  const progress = useValue(0)
  const pull = useValue(0)
  const [info, setInfo] = useState<{
    origin: InfoCardOrigin
    bounds: { left: number; width: number; height: number; bottom: number }
    pull?: InfoCardPull
  } | null>(null)
  // the root portal can outlive a covered chat and intercept the next chat's gestures.
  if (!active && info) setInfo(null)
  const showInfo = useStableCallback((pulled: boolean) => {
    const rect = capsuleRef.current?.getBoundingClientRect()
    if (!session || !rect || info) return
    void One.Haptics.impact('soft')
    dismissMobileKeyboard()
    progress.set(0)
    setInfo({
      origin: { x: left + (retro ? 0 : (width - rect.width) / 2), y: top + (hardwareSkin ? 4 : 0), width: rect.width, height: rect.height },
      bounds: { left, width, height: window.height, bottom },
      pull: pulled ? { drag: pull } : undefined,
    })
  })
  const openInfo = useStableCallback(() => showInfo(false))
  const closeInfo = useStableCallback(() => setInfo(null))
  const pullRef = useGesture(
    useMemo(
      () =>
        Gestures.pan({
          activeOffsetY: [-Infinity, 8],
          failOffsetX: [-12, 12],
          outputs: { translationY: pull },
          onStart: ({ translation }) => {
            pull.set(translation.y)
            showInfo(true)
          },
          onEnd: ({ translation, velocity }, success) => {
            const release = { translation: translation.y, velocity: success ? velocity.y : 0 }
            setInfo((shown) => (shown?.pull && !shown.pull.release ? { ...shown, pull: { ...shown.pull, release } } : shown))
          },
        }),
      [pull, showInfo],
    ),
  )
  const ref = useCallback((node: HTMLDivElement | null) => {
    capsuleRef.current = node
    return pullRef(node)
  }, [pullRef])
  const motion = useMemo(() => {
    const { clamp, multiply, subtract } = Values
    return { opacity: subtract(1, clamp(multiply(progress, 4), 0, 1)) }
  }, [progress])
  return {
    ref,
    motion,
    title: (
      <SessionTitleMenu
        menu={menu}
        branchLabel={branchLabel}
        launchId={launchId}
        chip={chip}
        onOpenInfo={session ? openInfo : undefined}
      />
    ),
    card: session && info ? (
      <ChatAgentInfoPortal
        origin={info.origin}
        bounds={info.bounds}
        progress={progress}
        pull={info.pull}
        session={session}
        branchLabel={branchLabel}
        chip={chip}
        menu={menu}
        onOpenDiff={onOpenDiff}
        onOpenSession={onOpenSession}
        onDismissed={closeInfo}
      />
    ) : null,
  }
}

// the identity on glass; the cap keeps a long slug or branch from spanning the column
export function ChatIdentityCapsule({ identity, top, left = 0, right = 0 }: {
  identity: ReturnType<typeof useChatIdentity>
  top: number
  left?: number
  right?: number
}) {
  const retro = useAppSkinId() === 'retro'
  return (
    <div {...capsule} style={retro ? { top, left, right, alignItems: 'stretch' } : { top, left: left + 10, right: right + 10 }}>
      <div ref={identity.ref} {...capsuleShell} className="tm-pip-pass" style={{ pointerEvents: 'auto' }} motion={identity.motion}>
        <ChatHeaderGlass radius={CAPSULE_RADIUS} centered>{identity.title}</ChatHeaderGlass>
      </div>
    </div>
  )
}

const ChatAgentInfoPortal = memo(function ChatAgentInfoPortal({
  origin,
  bounds,
  progress,
  pull,
  session,
  branchLabel,
  chip,
  menu,
  onOpenDiff,
  onOpenSession,
  onDismissed,
}: {
  origin: InfoCardOrigin
  bounds: { left: number; width: number; height: number; bottom: number }
  progress: ReturnType<typeof useValue<number>>
  pull?: InfoCardPull
  session: SessionRow
  branchLabel: string
  chip: ReactNode
  menu: SessionMenuContent
  onOpenDiff: () => void
  onOpenSession: (id: string) => void
  onDismissed: () => void
}) {
  const { rows } = useTeamMachineSessions()
  const machineId = session.machine_id
  const selectMachineLabel = useCallback(
    (machines: readonly MachineRow[]) => {
      if (!machineId) return undefined
      const machine = machines.find((candidate) => candidate.machine_id === machineId)
      return machine?.label ?? compactMachineLabels(machines)[machineId]
    },
    [machineId],
  )
  const machineLabel = useTeamMachineMachineRowsSelector(selectMachineLabel)
  return (
    <Portal hostName="root" name="agent-info-card" style={infoLayer}>
      <AgentInfoCard
        origin={origin}
        bounds={bounds}
        progress={progress}
        pull={pull}
        session={session}
        sessions={rows}
        branchLabel={branchLabel}
        machineLabel={machineLabel}
        chip={chip}
        menu={menu}
        diffFileCount={menu.diffFileCount ?? 0}
        onOpenDiff={onOpenDiff}
        onOpenSession={onOpenSession}
        onDismissed={onDismissed}
      />
    </Portal>
  )
})

// box-none: the full-width centering wrapper passes touches through to the feed.
const capsule = style(column, {
  position: 'absolute',
  alignItems: 'center',
  zIndex: 40,
  pointerEvents: 'none',
  userSelect: 'none',
})
const capsuleShell = style(column, {
  borderRadius: CAPSULE_RADIUS,
})
// above the board sheet, the pip deck and the placed composer.
const infoLayer = { ...overlayAbsoluteFill, zIndex: 100003 } as const

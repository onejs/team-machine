import { type MotionStyle, type Value } from 'one'
import { Gestures, useGesture } from 'one/gestures'
import { Values } from 'one/values'
import { memo, useCallback, useMemo, type ReactNode } from 'react'
import { Skinned } from 'one/skin'
import { Glass } from '~/ui/Glass'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { TE_FONT_MECH, TE_FONT_UI } from '~/interface/skins/teHardwareSkin'
import { ChevronLeft, ChevronRight, X } from '~/interface/icons/lucide'
import type { PipBandTitle } from './PipControlBand'
import {
  THROW_COMMIT_DISTANCE,
  DECK_SHEET_RADIUS,
  type FloatingPipStackProps,
} from './floatingPipStack'
import { useSession } from '~/features/session/useSession'
import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import { sessionDisplaySlug, sessionDisplayTitle } from './workspaceModel'
import { useStableCallback } from './useStableCallback'
import { useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import { compactMachineLabels, sessionMetaCard } from './overviewModel'
import { SessionRowMeta } from './SessionRowMeta'
import { clockTime, dayHeading } from './textUtils'

// the expanded card's header, the same for every card: title, then who sent
// it and when, with the sending session's info chip opposite.
export const PIP_BODY_RADIUS = 32
export const pipSheetFill = { position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 } as const

export function PipSheetShadow({
  height,
  radius = DECK_SHEET_RADIUS,
  motion,
}: {
  height: number
  radius?: number
  motion?: MotionStyle
}) {
  return <div className="tm-pip-sheet tm-pip-shadow" style={{ height, borderRadius: radius }} motion={motion} />
}

// the shadow a card drawn small as a tile casts, for a layer drawn at `scale`
// so it lands at the tile's size
export function pipTileShadow(scale: number) {
  return `0 ${4.4 / scale}px ${12 / scale}px light-dark(rgba(0, 0, 0, 0.15), rgba(0, 0, 0, 0.45))`
}

export function PipSheetGlass({ children, radius = DECK_SHEET_RADIUS }: { children?: ReactNode; radius?: number }) {
  const skinId = useAppSkinId()
  const fill = { ...pipSheetFill, pointerEvents: 'none' } as const
  if (skinId === 'retro') return <Skinned skin="retro.card" style={{ ...fill, borderRadius: radius }}>{children}</Skinned>
  if (skinId === 'hardware') return <Skinned skin="hardware.card" style={{ ...fill, borderRadius: radius }}>{children}</Skinned>
  return <Glass radius={radius} style={fill}>{children}</Glass>
}

export const PipDockedHeader = memo(function PipDockedHeader({
  title,
  compact,
  accessories,
}: {
  title: string | PipBandTitle
  compact: boolean
  accessories?: ReactNode
}) {
  const hardware = useAppSkinId() === 'hardware'
  const text = typeof title === 'string' ? title : title.title
  const subtitle = typeof title === 'string' ? undefined : title.subtitle
  if (compact) {
    return (
      <div className="tm-pip-deck-header tm-pip-deck-header-compact">
        <div className="tm-pip-deck-title-compact" style={hardware ? { fontFamily: TE_FONT_UI } : undefined}>{text}</div>
        <div className="tm-pip-deck-detail" style={hardware ? { fontFamily: TE_FONT_MECH, letterSpacing: 0.2 } : undefined}>{subtitle}</div>
        {accessories}
      </div>
    )
  }
  return (
    <div className="tm-pip-deck-header">
      <div
        className="tm-pip-deck-title"
        style={hardware ? { fontFamily: TE_FONT_UI, letterSpacing: -0.15 } : undefined}
      >
        {text}
      </div>
      {subtitle || accessories ? (
        <div className="tm-pip-deck-row">
          <div className="tm-pip-deck-detail" style={hardware ? { fontFamily: TE_FONT_MECH, letterSpacing: 0.2 } : undefined}>{subtitle}</div>
          {accessories}
        </div>
      ) : null}
    </div>
  )
})

// memoized with narrow reads: the shared overview rows object carries the
// session rows, so reading it re-rendered every card on each session tick
// though a header only shows its own project, worktree and machine rows.
const PipDeckHeaderChipInner = memo(function PipDeckHeaderChipInner({
  session,
  machine,
  shortLabel,
}: {
  session: SessionRow
  machine: MachineRow | undefined
  shortLabel: string | undefined
}) {
  const card = useMemo(() => {
    const map = machine ? new Map([[machine.machine_id, machine]]) : new Map<string, MachineRow>()
    const labels = session.machine_id && shortLabel ? { [session.machine_id]: shortLabel } : {}
    return sessionMetaCard(session, sessionDisplayTitle(session), map, labels)
  }, [machine, session, shortLabel])
  return <SessionRowMeta card={card} hideDuration />
})

const PipDeckHeaderChip = memo(function PipDeckHeaderChip({ session }: { session: SessionRow }) {
  const machineId = session.machine_id ?? undefined
  const selectMachine = useCallback(
    (rows: readonly MachineRow[]) =>
      machineId ? rows.find((candidate) => candidate.machine_id === machineId) : undefined,
    [machineId],
  )
  const selectShortLabel = useCallback(
    (rows: readonly MachineRow[]) =>
      machineId ? compactMachineLabels(rows)[machineId] : undefined,
    [machineId],
  )
  const machine = useTeamMachineMachineRowsSelector(selectMachine)
  const shortLabel = useTeamMachineMachineRowsSelector(selectShortLabel)
  return <PipDeckHeaderChipInner session={session} machine={machine} shortLabel={shortLabel} />
})

export const PipDeckHeader = memo(function PipDeckHeader({
  title,
  sessionId,
  sharedAtMs,
  compact,
}: {
  title: string | PipBandTitle
  sessionId?: string
  sharedAtMs?: number
  compact: boolean
}) {
  const { session } = useSession(sessionId)
  const text = typeof title === 'string' ? title : title.title
  const subtitle = typeof title === 'string' ? undefined : title.subtitle
  const agent = session ? sessionDisplaySlug(session) : undefined
  const when = sharedAtMs != null ? `${dayHeading(sharedAtMs)} ${clockTime(sharedAtMs)}` : undefined
  const detail = [agent, when, subtitle].filter(Boolean).join(', ')
  const chip = session ? <PipDeckHeaderChip session={session} /> : null
  return <PipDockedHeader title={{ title: text, subtitle: detail }} compact={compact} accessories={chip} />
})

export function PipDockClose({
  label,
  onClose,
  onCloseAll,
  live,
  color,
  size,
  reach,
}: {
  label: string
  onClose: () => void
  onCloseAll?: () => void
  live: boolean
  color: string
  size: number
  reach: number
}) {
  const handleLongPressCloseAll = useStableCallback(() => onCloseAll?.())
  const hasCloseAll = !!onCloseAll
  const holdGesture = useMemo(
    () => Gestures.longPress({ enabled: live && hasCloseAll, onStart: handleLongPressCloseAll }),
    [handleLongPressCloseAll, hasCloseAll, live]
  )
  const hold = useGesture(holdGesture)
  return (
    <div
      ref={hold}
      className="tm-pip-dock-action"
      data-one-id="pip-dock-close"
      style={{ '--one-hit-slop-bottom': `${reach}px`, '--one-hit-slop-right': `${reach / 2}px` }}
      role="button"
      aria-label={label}
      aria-description={onCloseAll ? 'Hold to close every card' : undefined}
      onClick={onClose}
    >
      <X size={size} color={color} />
    </div>
  )
}
export function ThrowBadges({ pos }: { pos: FloatingPipStackProps['pos'] }) {
  const { pageX } = pos
  const badges = useMemo(() => {
    const { add, atLeast, clamp, multiply } = Values
    const badge = (reach: number | Value<number>) => {
      const r = clamp(multiply(reach, 1 / THROW_COMMIT_DISTANCE), 0, 1)
      return {
        motion: { opacity: r, scale: add(0.85, multiply(0.15, r)) },
        solid: atLeast(r, 1),
      }
    }
    return {
      right: badge(pageX),
      left: badge(multiply(-1, pageX)),
    }
  }, [pageX])
  return (
    <div className="tm-pip-badges">
      <div className="tm-pip-badge tm-pip-badge-left" motion={badges.right.motion}>
        <ThrowBadge label="Back" solid={badges.right.solid}>
          <ChevronLeft size={26} color="white" />
        </ThrowBadge>
      </div>
      <div className="tm-pip-badge tm-pip-badge-right" motion={badges.left.motion}>
        <ThrowBadge label="Next" solid={badges.left.solid}>
          <ChevronRight size={26} color="white" />
        </ThrowBadge>
      </div>
    </div>
  )
}

function ThrowBadge({
  label,
  solid,
  children,
}: {
  label: string
  solid: Value<number>
  children: ReactNode
}) {
  const fill = useMemo(() => ({ opacity: solid }), [solid])
  return (
    <div className="tm-pip-badge-body">
      <div className="tm-pip-badge-circle">
        <div className="tm-pip-badge-fill" motion={fill} />
        <div className="tm-pip-badge-icon">{children}</div>
      </div>
      <span className="tm-pip-badge-label">{label}</span>
    </div>
  )
}

import { memo, useMemo, useState } from 'react'
import { statusTextToken } from './sessionStatus'
import { canShowSessionModelChip, SessionMarks, sessionModelEffortLabel } from './SessionModelChip'
import { SessionMetaHint } from './SessionMetaHint'
import { MetaSeparator } from './MetaSeparator'
import { machineColor, machineMark, machineTile } from './machineColor'
import { WorkingSpinner } from './Spinner'
import { monoText } from './OverviewMonoLabel'
import {
  formatStatusDuration,
  sessionAccountName,
  type OverviewCard as OverviewCardModel,
  type SessionMetaCard,
} from './overviewModel'
import { useClockTick } from './useNowTick'
import { useStableCallback } from './useStableCallback'
import { nowMs } from '~/features/tm/now'
import { IS_MACOS, IS_WEB } from '~/features/tm/platform'
import { modelDisplayLabel } from '~/features/tm/spawnModel'
import { sessionFasterSpeed } from '~/features/tm/sessionSpeed'
import { One, style, systemColor } from 'one'
import { column, row, singleLine, textSize } from '~/interface/layout'
import { META_FONT, useShadowScheme, type ShadowScheme } from './style'

// a machine name longer than this gives way to its initials
const MACHINE_NAME_FIT = 10

const desktopMetaRow = style(row, { alignItems: 'center', gap: 6, flexShrink: 0, minWidth: 0 })
const desktopMetaText = style(textSize[4], singleLine, {
  fontSize: 11,
  lineHeight: '16px',
  color: 'var(--color10)',
  flexShrink: 1,
  fontVariant: 'tabular-nums',
})

const compactMeta = style(row, { maxWidth: 104, minWidth: 0, gap: 5, alignItems: 'center' })

const compactStatusDot = style(column, { width: 5, height: 5, borderRadius: 3, flexShrink: 0 })
const workingCompactDot = style(compactStatusDot, { backgroundColor: 'var(--green10)' })
const waitingCompactDot = style(compactStatusDot, { backgroundColor: 'var(--yellow10)' })

// the Mac's row details share secondaryLabelColor with the branch beside them
const compactAgeText = style(textSize[4], {
  flexShrink: 0,
  fontSize: 11,
  lineHeight: '14px',
  color: IS_MACOS ? `var(--sidebar-row-secondary, ${systemColor.secondaryLabel})` : 'var(--color10)',
  fontVariant: 'tabular-nums',
})

export const SESSION_META_PILL_HEIGHT = 20
const PILL_INSET_Y = 1
const PILL_INNER_HEIGHT = SESSION_META_PILL_HEIGHT - PILL_INSET_Y * 2
const PILL_INSET_X = 2.5
const PILL_GAP = 3
const MACHINE_NAME_WIDTH = 6
const DURATION_WIDTH = 18

const metaPill = style(row, {
  position: 'relative',
  alignItems: 'center',
  flexShrink: 0,
  gap: PILL_GAP,
  height: SESSION_META_PILL_HEIGHT,
  borderColor: 'color-mix(in srgb, var(--color6) 80%, transparent)',
  borderStyle: 'solid',
  borderWidth: IS_WEB || IS_MACOS ? 0 : 'var(--hairline)',
  borderRadius: 6,
  paddingInline: PILL_INSET_X,
  paddingBlock: PILL_INSET_Y,
  backgroundColor: 'light-dark(rgba(255, 255, 255, 0.4), rgba(0, 0, 0, 0.36))',
  overflow: 'hidden',
})
// on a toolbar the marks sit straight on the bar's glass
const bareMetaPill = style(metaPill, { backgroundColor: 'transparent', borderWidth: 0, paddingInline: 0 })
const machineWashFrame = style(column, {
  position: 'absolute', top: 0, left: 0, bottom: 0, width: 18, pointerEvents: 'none',
})
const machineBadge = style(column, {
  alignSelf: 'stretch', width: MACHINE_NAME_WIDTH, flexShrink: 0, overflow: 'visible',
  alignItems: 'center', justifyContent: 'center',
})
function machineSeed(machine: { machine_id?: string | null; label?: string | null }, label?: string | null) {
  return machine.machine_id || machine.label || label || ''
}
function machineWash(seed: string) {
  return `linear-gradient(to right, ${machineTile(seed, 0.2)}, ${machineTile(seed, 0.12)} 50%, ${machineTile(seed, 0)})`
}
const machineBadgeLabel = style(textSize[1], {
  fontFamily: 'ui-monospace, Menlo, monospace',
  fontSize: 8.5,
  lineHeight: '10px',
  fontWeight: '800',
  letterSpacing: 0,
  whiteSpace: 'nowrap',
  // turned on its side, the line's ascent and descent leave the capitals off the wash's
  // middle, by each text engine's own amount (measured at 3x)
  position: 'relative',
  left: IS_WEB ? 0 : IS_MACOS ? 0.5 : 0.75,
  top: One.platform === 'ios' ? -0.33 : 0,
  transform: 'rotate(-90deg)',
})
const attentionText = style(monoText, singleLine, {
  color: 'var(--yellow11)',
  fontSize: 11,
  lineHeight: `${PILL_INNER_HEIGHT}px`,
  flexShrink: 0,
})
// fixed-width vertical stack of last-active (top) and total-active (bottom)
// with no divider, so every info chip holds one steady width across rows.
const durationStack = style(column, {
  width: DURATION_WIDTH,
  height: PILL_INNER_HEIGHT,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  // iOS sets the two 8px lines half a point above the pill's middle (measured at 3x)
  position: 'relative',
  top: One.platform === 'ios' ? 0.5 : 0,
})
const durationLine = style(textSize[1], {
  fontFamily: META_FONT,
  lineHeight: '8px',
  fontWeight: '600',
  fontVariant: 'tabular-nums',
  textAlign: 'center',
  whiteSpace: 'nowrap',
})
const durationTotalLine = style(durationLine, {
  opacity: 0.62,
})
const ageActivityGroup = style(row, { alignItems: 'center', gap: 2, flexShrink: 0 })

const MetaMachineBadge = memo(function MetaMachineBadge({
  machine,
  label,
  scheme,
}: {
  machine: { machine_id?: string | null; label?: string | null }
  label: string
  scheme?: ShadowScheme
}) {
  const ownScheme = useShadowScheme()
  const seed = machineSeed(machine, label)
  const light = (scheme ?? ownScheme) === 'light'
  return (
    <div {...machineBadge}>
      <span {...machineBadgeLabel} style={{ color: light ? machineMark(seed, false) : machineColor(seed) }}>{label}</span>
    </div>
  )
})

// every chip's times share one size; only a rare four-letter label ("12mo") shrinks its stack.
function durationFontSize(length: number) {
  return length <= 3 ? 7 : Math.max(5.5, 21 / length)
}

function useSessionAges(startedAtMs?: number | null, statusSinceMs?: number | null) {
  const [tick, setTick] = useState(0)
  const ages = useMemo(() => {
    const now = nowMs()
    return {
      activeAge: formatStatusDuration(statusSinceMs ?? 0, now),
      totalAge: formatStatusDuration(startedAtMs ?? 0, now),
    }
  }, [startedAtMs, statusSinceMs, tick])
  const update = useStableCallback((now: number) => {
    if (
      formatStatusDuration(statusSinceMs ?? 0, now) !== ages.activeAge ||
      formatStatusDuration(startedAtMs ?? 0, now) !== ages.totalAge
    ) setTick(now)
  })
  useClockTick(update)
  return ages
}

const SessionDurationStack = memo(function SessionDurationStack({
  startedAtMs,
  statusSinceMs,
  color,
  hidden,
}: {
  startedAtMs?: number | null
  statusSinceMs?: number | null
  color: string
  hidden: boolean
}) {
  const { activeAge, totalAge } = useSessionAges(startedAtMs, statusSinceMs)
  const top = activeAge || totalAge
  const bottom = activeAge ? totalAge : ''
  const fontSize = durationFontSize(Math.max(top.length, bottom.length))
  return (
    <div
      {...durationStack}
      aria-hidden={hidden || (!top && !bottom) || undefined}
      aria-label={top ? `Last active ${top}${bottom ? `, total ${bottom}` : ''}` : undefined}
    >
      {top ? (
        <span {...durationLine} style={{ color, fontSize }}>
          {top}
        </span>
      ) : null}
      {bottom ? (
        <span {...durationTotalLine} style={{ color, fontSize }}>
          {bottom}
        </span>
      ) : null}
    </div>
  )
})

const CompactSidebarRowMeta = memo(function CompactSidebarRowMeta({
  card,
  hasMachineChip,
  showModelChip,
  accountLabel,
  speedLabel,
  working,
  isWaiting,
}: {
  card: SessionMetaCard
  hasMachineChip: boolean
  showModelChip: boolean
  accountLabel?: string
  speedLabel?: string
  working: boolean
  isWaiting: boolean
}) {
  const { activeAge, totalAge } = useSessionAges(card.startedAtMs, card.statusSinceMs)
  const model = showModelChip && card.session.model ? modelDisplayLabel(card.session.model) : undefined
  const age = activeAge || totalAge
  return (
    <div
      {...compactMeta}
      role="group"
      aria-label={[
        card.status,
        model,
        hasMachineChip ? card.machineShortLabel : undefined,
        accountLabel ? `account ${accountLabel}` : undefined,
        speedLabel,
        age ? `activity ${age}` : undefined,
      ].filter(Boolean).join(', ')}
    >
      {working || isWaiting ? <div {...(isWaiting ? waitingCompactDot : workingCompactDot)} /> : null}
      {/* a working session's age is always now: its dot says it */}
      {age && !working ? <span {...compactAgeText}>{age}</span> : null}
    </div>
  )
})

// compact session metadata for overview rows and the mobile chat header.
// workspace/repo is not part of this row: the session header renders it to the
// right of these marks so it is not mixed into machine/model/account.
// the trailing time cell ticks on its own 30s clock so the rows and chips that
// host this pill do not re-render for it.
export const SessionRowMeta = memo(function SessionRowMeta({
  card,
  color,
  attentionLabel,
  compactSidebar,
  showMachine = true,
  showModel = true,
  showAccount = true,
  hideDuration = false,
  offline = false,
  age = true,
  shrink,
  scheme,
  bare,
  onPress,
}: {
  card: SessionMetaCard
  color?: string
  attentionLabel?: string
  compactSidebar?: boolean
  // false: the chip holds where a session runs and on what, and its age is drawn
  // elsewhere; 'touch': the age shows in the chip only under the touch condition
  age?: boolean | 'touch'
  showMachine?: boolean
  // the desktop sidebar turns the model/effort chip off: the rail is a scanning
  // surface, and which model a session runs on is not what you scan it for.
  showModel?: boolean
  showAccount?: boolean
  // a chat header keeps its working spinner but not the duration it already shows elsewhere
  hideDuration?: boolean
  offline?: boolean
  shrink?: number
  scheme?: ShadowScheme
  bare?: boolean
  onPress?: () => void
}) {
  const ageToken = statusTextToken(card.status)
  const ageColor = color || (IS_MACOS && ageToken === 'color9' ? systemColor.tertiaryLabel : `var(--${ageToken})`)
  const showModelChip = showModel && canShowSessionModelChip(card.session)
  const speedLabel = sessionFasterSpeed(card.session)?.label
  // read off the row itself rather than through a prop every caller has to
  // remember: that prop existed, nobody passed it, and the account quietly
  // vanished from every surface that shows a session.
  const accountLabel = showAccount ? sessionAccountName(card.session) : undefined
  const machine = showMachine ? card.machine : undefined
  const isWaiting = card.status === 'waiting'
  const working = card.status === 'working'

  if (!age && !IS_MACOS) {
    // the web sidebar's second line names where and on what as words; the rest of the
    // session's setup waits in the model's tooltip. the Mac draws the info chip
    const machineName = machine?.label
    const machineLabel = machineName && machineName.length > MACHINE_NAME_FIT ? card.machineShortLabel : machineName
    const model = showModelChip && card.session.model ? modelDisplayLabel(card.session.model) : undefined
    if (!machineLabel && !model) return null
    const modelHint = [
      sessionModelEffortLabel(card.session),
      accountLabel ? `account ${accountLabel}` : undefined,
      speedLabel,
    ].filter(Boolean).join(', ')
    return (
      <div {...desktopMetaRow}>
        {machineLabel && machineName && machineLabel !== machineName ? (
          <SessionMetaHint hint={machineName}><span {...desktopMetaText}>{machineLabel}</span></SessionMetaHint>
        ) : machineLabel ? <span {...desktopMetaText}>{machineLabel}</span> : null}
        {machineLabel && model ? <MetaSeparator /> : null}
        {model ? <SessionMetaHint hint={modelHint}><span {...desktopMetaText}>{model}</span></SessionMetaHint> : null}
      </div>
    )
  }

  if (compactSidebar) {
    return (
      <CompactSidebarRowMeta
        card={card}
        hasMachineChip={!!machine}
        showModelChip={showModelChip}
        accountLabel={accountLabel}
        speedLabel={speedLabel}
        working={working}
        isWaiting={isWaiting}
      />
    )
  }

  const ageMarks = age ? (
    <div {...ageActivityGroup}>
      <SessionDurationStack
        startedAtMs={card.startedAtMs}
        statusSinceMs={card.statusSinceMs}
        color={ageColor}
        hidden={hideDuration}
      />
      <WorkingSpinner height={PILL_INNER_HEIGHT - 5} width={3} active={working} offline={offline} />
    </div>
  ) : null
  return (
    <div
      {...(bare ? bareMetaPill : metaPill)}
      aria-label={onPress ? `${card.title} metadata. Scroll session list to the top` : `${card.title} metadata`}
      role={onPress ? 'button' : 'group'}
      style={{
        ...(shrink ? { flexShrink: shrink, minWidth: 0 } : undefined),
        userSelect: onPress ? 'none' : undefined,
      }}
      onClick={onPress}
    >
      {machine ? (
        <>
          {!(IS_WEB || IS_MACOS) ? (
            <div {...machineWashFrame} style={{ backgroundImage: machineWash(machineSeed(machine, card.machineShortLabel)) }} />
          ) : null}
          <SessionMetaHint hint={card.session.execution_target ? `${machine.label}, ${card.session.execution_target}` : machine.label}>
            <MetaMachineBadge machine={machine} label={card.machineShortLabel || (machine.label || machine.machine_id || '??').slice(0, 3)} scheme={scheme} />
          </SessionMetaHint>
        </>
      ) : null}

      <SessionMarks session={card.session} account={showAccount} model={showModel} />

      {attentionLabel ? (
        <span {...attentionText}>
          {attentionLabel}
        </span>
      ) : null}

      {age === 'touch' ? <span {...touchAge}>{ageMarks}</span> : age ? ageMarks : null}
    </div>
  )
})

// on the web the page serves both inputs, so the age's marks sit in the pill as its
// own items under the touch condition
const touchAge = style({ display: { default: 'none', touch: 'contents' } })

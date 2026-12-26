import { memo } from 'react'
import type { ApiResolvedRunnerSchema } from '~/features/tm/api'
import {
  effortDisplayLabel,
  effortOptionsForHarness,
  modelChipLabel,
  modelDisplayLabel,
  modelFullLabel,
} from '~/features/tm/spawnModel'
import { sessionFasterSpeed, type SessionSpeedSource } from '~/features/tm/sessionSpeed'
import { backendProvider, harnessBrand, type BackendIdentitySession, type Harness } from './modelLogoData'
import { HarnessLogo } from './modelLogos'
import { machineColor } from './machineColor'
import { sessionAccountName } from './overviewModel'
import { SessionMetaHint } from './SessionMetaHint'
import { SessionSpeedMark } from './SessionSpeedMark'
import { One, style } from 'one'
import { column, row, textSize } from '~/interface/layout'
import { META_FONT } from './style'

// one mark per session: the provider's logo (with account initial on its bottom
// left and a faster speed's bolt on its bottom right), followed by a compact vertical stack of model initial (top) and effort
// pie (bottom) mirroring the machine status stack on the left of the chip.
const MARK_HEIGHT = 18
const LOGO_SIZE = 14.5
// how far in from the logo's bottom corners the account initial and the speed bolt are centered
const ACCOUNT_INSET_X = 3.4
const ACCOUNT_INSET_Y = 3.7
const SPEED_INSET_X = 2.4
const SPEED_INSET_Y = 3.7
const ACCOUNT_LETTER = 7.5
const ACCOUNT_BOX = 12
const SPEED_BOLT = 10
const LOGO_LEFT = 0.55
const LOGO_TOP = (MARK_HEIGHT - LOGO_SIZE) / 2
const STACK_GAP = 5 / 3
const STACK_WIDTH = 8.5
const STACK_HEIGHT = 16
const MODEL_LETTER = 9
const PIE_SIZE = 11
const PIE_DRAWN = 7.5
const MARK_LOGO_WIDTH = LOGO_LEFT + LOGO_SIZE
const MARK_FULL_WIDTH = MARK_LOGO_WIDTH + STACK_GAP + STACK_WIDTH
const OUTLINE_OFFSETS = [[-0.9, 0], [0.9, 0], [0, -0.9], [0, 0.9], [-0.65, -0.65], [0.65, -0.65], [-0.65, 0.65], [0.65, 0.65]] as const
const WEB_OUTLINE_SHADOW = OUTLINE_OFFSETS.map(([dx, dy]) => `${dx}px ${dy}px 0 var(--background)`).join(', ')
const LETTER_NUDGE_Y = One.platform === 'ios' ? 1 / 3 : 0
// raises the stack onto the midline: the letter's line box leaves room above its capital
const STACK_NUDGE_Y = -0.75

const markGroup = style(row, { alignItems: 'center', flexShrink: 0, userSelect: 'none' })
const logoWrap = style({ position: 'relative', zIndex: 0, flexShrink: 0 })
const logoFrame = style(row, { position: 'absolute', alignItems: 'center', justifyContent: 'center' })
const modelEffortStack = style(column, { position: 'relative', alignItems: 'center', justifyContent: 'space-between', flexShrink: 0 })
const modelStackLabel = style(textSize[1], {
  textAlign: 'center',
  fontFamily: META_FONT,
  fontWeight: '800',
  letterSpacing: 0,
  whiteSpace: 'nowrap',
})
const speedCorner = style({ position: 'absolute' })
const effortPie = style({ display: 'block', flexShrink: 0 })
const initialLabel = style(textSize[1], {
  position: 'absolute',
  textAlign: 'center',
  fontFamily: META_FONT,
  letterSpacing: 0,
  whiteSpace: 'nowrap',
})

function accountCorner(scale: number, size: number) {
  const x = (LOGO_LEFT + ACCOUNT_INSET_X) * scale
  const y = (LOGO_TOP + LOGO_SIZE - ACCOUNT_INSET_Y) * scale
  return { left: x - size / 2, top: y - size / 2 }
}

const AccountInitial = memo(function AccountInitial({
  initial,
  color,
  scale,
}: {
  initial: string
  color: string
  scale: number
}) {
  const box = ACCOUNT_BOX * scale
  const corner = accountCorner(scale, box)
  const condense = initial === 'W' || initial === 'M' ? 'scaleX(0.75)' : undefined
  if (One.platform === 'web') {
    return (
      <span
        {...initialLabel}
        style={{
          left: corner.left,
          top: corner.top + LETTER_NUDGE_Y,
          width: box,
          lineHeight: `${box}px`,
          fontSize: ACCOUNT_LETTER * scale,
          fontWeight: '900',
          color,
          textShadow: WEB_OUTLINE_SHADOW,
          transform: condense,
        }}
      >
        {initial}
      </span>
    )
  }
  const baseStyle = {
    width: box,
    lineHeight: `${box}px`,
    fontSize: ACCOUNT_LETTER * scale,
    fontWeight: '900',
    transform: condense,
  } as const
  return (
    <>
      {OUTLINE_OFFSETS.map(([dx, dy], index) => (
        <span
          key={index}
          {...initialLabel}
          style={{ ...baseStyle, left: corner.left + dx, top: corner.top + LETTER_NUDGE_Y + dy, color: 'var(--background)' }}
        >
          {initial}
        </span>
      ))}
      <span
        {...initialLabel}
        style={{ ...baseStyle, left: corner.left, top: corner.top + LETTER_NUDGE_Y, color }}
      >
        {initial}
      </span>
    </>
  )
})

// A reported model gets the compact one-letter + effort-pie treatment even
// when its runner is new to the catalog. Plain shells report no model.
export function canShowSessionModelChip(session: { model?: string | null }) {
  return !!session.model?.trim()
}

export function defaultEffortForModel(harness: string | undefined, model?: string | null): string | undefined {
  if (!model?.trim()) return undefined
  const lower = model.trim().toLowerCase()
  if (lower.includes('opus')) return 'xhigh'
  if (lower.includes('fable')) return 'high'
  if (lower.includes('sonnet')) return 'high'
  if (lower.includes('haiku')) return 'medium'
  if (harness === 'claude') return 'high'
  if (harness === 'grok' || harness === 'agy' || harness === 'gemini') return 'high'
  if (harness === 'muse' || harness === 'muse-spark' || harness === 'meta') return 'high'
  return undefined
}

export function normalizeSessionEffort(effort?: string | null): string | undefined {
  const trimmed = effort?.trim().toLowerCase()
  if (!trimmed || trimmed === '0' || trimmed === 'none' || trimmed === 'null' || trimmed === 'undefined') {
    return undefined
  }
  return trimmed
}

// The same two facts the compact row encodes, spelled out for surfaces with
// room for words ("Fable 5, High"). Both labels stay catalog-driven.
export function sessionModelEffortLabel(session: {
  harness: Harness
  model?: string | null
  effort?: string | null
  runner_schema?: ApiResolvedRunnerSchema | null
}) {
  if (!session.model?.trim()) return ''
  const model = modelFullLabel(session.model)
  const effectiveEffort = normalizeSessionEffort(session.effort) || defaultEffortForModel(session.harness, session.model)
  const effort = effortDisplayLabel(
    effectiveEffort,
    configuredEffortLabel(session.runner_schema, effectiveEffort),
  )
  return effort ? `${model}, ${effort}` : model
}

export type SessionMarksSession = BackendIdentitySession & {
  harness: Harness
  model?: string | null
  effort?: string | null
  runner_schema?: ApiResolvedRunnerSchema | null
  launch_account?: ({ name?: string | null } & NonNullable<SessionSpeedSource['launch_account']>) | null
} & Pick<SessionSpeedSource, 'runner_options'>

export function sameSessionMarks(a: SessionMarksSession | undefined, b: SessionMarksSession | undefined) {
  if (a === b) return true
  if (!a || !b) return false
  return a.harness === b.harness
    && a.model === b.model
    && a.effort === b.effort
    && a.runner_schema === b.runner_schema
    && sessionAccountName(a) === sessionAccountName(b)
    && sessionFasterSpeed(a)?.id === sessionFasterSpeed(b)?.id
    && backendProvider(a) === backendProvider(b)
}

// which account a session burns and what it runs, as one mark
export const SessionMarks = memo(function SessionMarks({
  session,
  account = true,
  model = true,
  logoOnly = false,
  scale = 1,
}: {
  session: SessionMarksSession
  account?: boolean
  model?: boolean
  // the harness logo alone, its account, model and effort read on hover
  logoOnly?: boolean
  scale?: number
}) {
  const accountLabel = account ? sessionAccountName(session) : undefined
  const modelName = model && canShowSessionModelChip(session) ? session.model!.trim() : undefined
  if (!accountLabel && !modelName) return null
  // brand by the true backend, not the harness binary: a Muse session runs
  // the `claude` harness against Meta, so its mark wears Meta's brand.
  const provider = backendProvider(session) || undefined
  const brand = harnessBrand(provider ?? session.harness)
  // monochrome logos follow the current scheme for contrast; a brand whose plate
  // is neutral black draws its model initial and pie in the scheme's ink too
  const bare = brand?.bare
  const monochrome = !bare || ['#000000', '#ffffff', '#1e1e1e', '#000', '#fff'].includes(bare.toLowerCase())
  const ink = bare ?? 'var(--color12)'
  const effort = modelName ? sessionEffort(session) : undefined
  const accountSeed = accountLabel?.trim().toLowerCase()
  const speed = modelName ? sessionFasterSpeed(session) : undefined
  const hint = [accountLabel && `Account ${accountLabel}`, modelName && sessionModelEffortLabel(session), speed?.label].filter(Boolean).join(', ')
  const logo = LOGO_SIZE * scale
  const pie = PIE_DRAWN * scale
  const hasStack = !logoOnly && Boolean(modelName || (effort && effort.count > 0))
  const modelInitial = modelName ? modelChipLabel(modelName) : undefined
  const condenseModel = modelInitial === 'W' || modelInitial === 'M' ? 'scaleX(0.75)' : undefined
  return (
    <SessionMetaHint hint={hint}>
      <div
        {...markGroup}
        role="group"
        aria-label={[
          accountLabel && `Account ${accountLabel}`,
          modelName && `${provider ?? session.harness ?? 'session'} ${modelDisplayLabel(modelName)} effort ${effort!.label}`,
          speed && `${speed.label} speed`,
        ].filter(Boolean).join(', ')}
        style={{
          width: (hasStack ? MARK_FULL_WIDTH : MARK_LOGO_WIDTH) * scale,
          height: MARK_HEIGHT * scale,
          gap: hasStack ? STACK_GAP * scale : 0,
        }}
      >
        {/* the group's label says all of this, and one hidden box costs iOS one view instead of one for each letter copy */}
        <div {...logoWrap} aria-hidden style={{ width: MARK_LOGO_WIDTH * scale, height: MARK_HEIGHT * scale }}>
          <div {...logoFrame} style={{ left: LOGO_LEFT * scale, top: LOGO_TOP * scale, width: logo, height: logo }}>
            <HarnessLogo harness={provider ?? session.harness} size={logo} color={monochrome ? 'color12' : bare} singleLetter />
          </div>
          {accountSeed && !logoOnly ? <AccountInitial initial={accountSeed.charAt(0).toUpperCase() || '?'} color={machineColor(accountSeed)} scale={scale} /> : null}
          {speed && !logoOnly ? (
            <div
              {...speedCorner}
              style={{
                left: (LOGO_LEFT + LOGO_SIZE - SPEED_INSET_X - SPEED_BOLT / 2) * scale,
                top: (LOGO_TOP + LOGO_SIZE - SPEED_INSET_Y - SPEED_BOLT / 2) * scale,
              }}
            >
              <SessionSpeedMark speed={speed.id} size={SPEED_BOLT * scale} outlined />
            </div>
          ) : null}
        </div>
        {hasStack ? (
          <div {...modelEffortStack} aria-hidden style={{ width: STACK_WIDTH * scale, height: STACK_HEIGHT * scale, top: STACK_NUDGE_Y * scale }}>
            {modelInitial ? (
              <span
                {...modelStackLabel}
                style={{
                  color: ink,
                  fontSize: MODEL_LETTER * scale,
                  lineHeight: `${MODEL_LETTER * scale}px`,
                  transform: condenseModel,
                }}
              >
                {modelInitial}
              </span>
            ) : null}
            {effort && effort.count > 0 ? (
              <EffortPie count={effort.count} filled={effort.filled} fillColor={ink} size={pie} />
            ) : null}
          </div>
        ) : null}
      </div>
    </SessionMetaHint>
  )
})

function sessionEffort(session: SessionMarksSession) {
  const model = session.model!
  const effectiveEffort = normalizeSessionEffort(session.effort) || defaultEffortForModel(session.harness, model)
  const configuredLabel = configuredEffortLabel(session.runner_schema, effectiveEffort)
  const options = effortOptionsForHarness(
    session.harness,
    model,
    effectiveEffort,
    configuredLabel,
    session.runner_schema?.options.effort?.values.flatMap((choice) =>
      typeof choice.value === 'string'
        ? [{ id: choice.value.trim().toLowerCase(), label: choice.label ?? choice.value }]
        : []
    ),
  )
  return {
    count: options.length,
    filled: options.findIndex((option) => option.id === effectiveEffort) + 1,
    label: effortDisplayLabel(effectiveEffort, configuredLabel) ?? 'Default',
  }
}

function configuredEffortLabel(
  runnerSchema: ApiResolvedRunnerSchema | null | undefined,
  effort: string | null | undefined,
) {
  const active = effort?.trim().toLowerCase()
  if (!active) return undefined
  return runnerSchema?.options.effort?.values.find(
    (choice) => typeof choice.value === 'string' && choice.value.trim().toLowerCase() === active,
  )?.label
}

const pieGeometryCache = new Map<string, readonly { d: string; filled: boolean }[]>()

// the gap between pieces, in pie units
const PIE_GAP = 1.1

// each piece is its own sector, pushed out along its middle so the gap between
// neighbors keeps one width from the rim to the center, and shrunk to stay round
function pieGeometry(count: number, filled: number) {
  const clamped = Math.max(0, Math.min(filled, count))
  const key = `${count}:${clamped}`
  const cached = pieGeometryCache.get(key)
  if (cached) return cached
  const center = PIE_SIZE / 2
  const pieces: { d: string; filled: boolean }[] = []
  if (count === 1) {
    pieces.push({ d: `M ${center} 0 A ${center} ${center} 0 1 1 ${center - 0.001} 0 Z`, filled: clamped > 0 })
  } else {
    const span = (Math.PI * 2) / count
    const push = PIE_GAP / 2 / Math.sin(span / 2)
    const radius = center - push
    for (let index = 0; index < count; index += 1) {
      const start = index * span - Math.PI / 2
      const middle = start + span / 2
      const x = center + Math.cos(middle) * push
      const y = center + Math.sin(middle) * push
      const point = (angle: number) => `${x + Math.cos(angle) * radius} ${y + Math.sin(angle) * radius}`
      pieces.push({
        d: `M ${x} ${y} L ${point(start)} A ${radius} ${radius} 0 ${span > Math.PI ? 1 : 0} 1 ${point(start + span)} Z`,
        filled: index < clamped,
      })
    }
  }
  pieGeometryCache.set(key, pieces)
  return pieces
}

const EffortPie = memo(function EffortPie({
  count,
  filled,
  fillColor,
  size,
}: {
  count: number
  filled: number
  fillColor: string
  size: number
}) {
  return (
    <svg
      {...effortPie}
      width={size}
      height={size}
      viewBox={`0 0 ${PIE_SIZE} ${PIE_SIZE}`}
      aria-hidden
      style={{ color: fillColor }}
    >
      {pieGeometry(count, filled).map((piece, index) => (
        <path key={index} d={piece.d} fill="currentColor" opacity={piece.filled ? 1 : 0.34} />
      ))}
    </svg>
  )
})

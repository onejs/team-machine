import { memo } from 'react'
import { IS_MACOS } from '~/features/tm/platform'
import { Funnel, Inbox, RotateCcw } from '~/interface/icons/lucide'
import { CHIP_GLYPH, CHIP_ICON_SIZE, ChipBody } from './footerChip'
import { One, style } from 'one'
import * as UI from 'one/ui'
import { useTeamMachineCommands } from '~/features/tm/store'
import type { RestartPolicy, SessionRow } from '~/features/tm/zeroSchema'
import { row, singleLine, textSize } from '~/interface/layout'
import { showToast } from '../platform/toast'
import { menuPopup } from './menuActions'

export const throttleMinutes = [1, 5, 10, 20, 30, 60, 0] as const
export const restartLabels = {
  off: 'Off',
  same_group: 'Same group',
  same_model: 'Same model',
} satisfies Record<RestartPolicy, string>
export const restartPolicies = Object.keys(restartLabels) as RestartPolicy[]
export const finalUpdateLabels = {
  on: 'Send final messages to me',
  off: 'Keep final messages in the chat',
} as const
const finalUpdateChoices = ['on', 'off'] as const

// each control is the info chip used across the chat: a small icon and a short
// value, dimmed when the control is off, opening its choices on tap
const chips = style(row, { alignItems: 'center', gap: IS_MACOS ? 4 : 2, userSelect: 'none' })
// on the Mac glass composer keep controls calm and unboxed at rest, tinting on hover
const chip = style(row, {
  alignItems: 'center',
  gap: 4,
  height: IS_MACOS ? 24 : 22,
  paddingLeft: IS_MACOS ? 7 : 5,
  paddingRight: IS_MACOS ? 7 : 5,
  borderRadius: IS_MACOS ? 12 : 6,
  '--one-hit-slop': 4,
  backgroundColor: IS_MACOS
    ? {
        default: 'transparent',
        hover: 'light-dark(rgba(0, 0, 0, 0.065), rgba(255, 255, 255, 0.1))',
        active: 'light-dark(rgba(0, 0, 0, 0.11), rgba(255, 255, 255, 0.16))',
      }
    : { default: 'transparent', hover: 'var(--color4)', active: 'var(--color5)' },
})
// the chat footer's chips butt up against each other: their padding is the gap
const footerChips = style(row, { alignItems: 'center' })
const chipValue = style(textSize[1], singleLine, { color: 'var(--color11)', fontWeight: '600' })

export const ChatControlChips = memo(function ChatControlChips({
  session,
  showThrottle = true,
  showRestart = true,
  showFinalUpdates = true,
  footer = false,
}: {
  session: SessionRow
  showThrottle?: boolean
  showRestart?: boolean
  showFinalUpdates?: boolean
  footer?: boolean
}) {
  const { setSessionThrottle, setSessionRestartPolicy, setSessionFinalUpdates } =
    useTeamMachineCommands()
  const controls = session.chat_controls
  if (!controls) return null

  const minutes = controls.throttle_ms / 60_000
  const throttleLabel = controls.next_wake ? 'Next wake' : formatMinutes(minutes)
  const throttleValue = controls.next_wake ? 'wake' : minutes === 0 ? undefined : shortMinutes(minutes)
  const restartLabel = controls.restart_policy ? restartLabels[controls.restart_policy] : 'Auto'

  async function apply(kind: string, update: () => Promise<void>) {
    if (One.platform === 'ios') void One.Haptics.selection()
    try {
      await update()
    } catch (error) {
      showToast(`Could not set ${kind}`, {
        type: 'error',
        description: error instanceof Error ? error.message : String(error),
      })
    }
  }

  return (
    <div {...(footer ? footerChips : chips)}>
      {showThrottle ? (
        <ControlChip
          label="Throttle"
          value={throttleLabel}
          icon={Funnel}
          // the funnel's ink fills nearly its whole box; at the shared size it
          // reads a size larger than its neighbors
          iconSize={12}
          short={throttleValue}
          off={!controls.next_wake && minutes === 0}
          footer={footer}
          items={throttleMinutes}
          selected={controls.next_wake ? null : minutes}
          format={formatMinutes}
          onSelect={(minutes) => void apply('throttle', () => setSessionThrottle(session.id, minutes))}
        />
      ) : null}
      {showRestart ? (
        <ControlChip
          label="Restart"
          value={restartLabel}
          icon={RotateCcw}
          off={controls.restart_policy === 'off'}
          footer={footer}
          items={restartPolicies}
          selected={controls.restart_policy}
          format={(policy) => restartLabels[policy]}
          onSelect={(policy) =>
            void apply('restart policy', () => setSessionRestartPolicy(session.id, policy))
          }
        />
      ) : null}
      {showFinalUpdates && controls.final_updates !== undefined ? (
        <ControlChip
          label="Final messages"
          value={controls.final_updates ? 'On' : 'Off'}
          icon={Inbox}
          off={!controls.final_updates}
          footer={footer}
          items={finalUpdateChoices}
          selected={controls.final_updates ? 'on' : 'off'}
          format={(choice) => finalUpdateLabels[choice]}
          onSelect={(choice) =>
            void apply('final messages', () => setSessionFinalUpdates(session.id, choice === 'on'))
          }
        />
      ) : null}
    </div>
  )
})

export function formatMinutes(minutes: number) {
  if (minutes === 0) return 'Off'
  if (minutes < 1) return `${Math.round(minutes * 60)} sec`
  return `${Math.round(minutes * 10) / 10} min`
}

function shortMinutes(minutes: number) {
  return minutes < 1 ? `${Math.round(minutes * 60)}s` : `${Math.round(minutes * 10) / 10}m`
}

function ControlChip<T extends string | number>({
  label,
  value,
  icon: Icon,
  iconSize = CHIP_ICON_SIZE,
  short,
  off = false,
  footer,
  items,
  selected,
  format,
  onSelect,
}: {
  label: string
  value: string
  icon: typeof Funnel
  iconSize?: number
  short?: string
  off?: boolean
  footer: boolean
  items: readonly T[]
  selected: T | null
  format: (item: T) => string
  onSelect: (item: T) => void
}) {
  const glyph = CHIP_GLYPH
  const chipNode = footer ? (
    <ChipBody
      icon={<Icon size={glyph.size * iconSize / CHIP_ICON_SIZE} color={glyph.color} strokeWidth={glyph.strokeWidth && glyph.strokeWidth * CHIP_ICON_SIZE / iconSize} />}
      iconSize={iconSize}
      label={short}
    />
  ) : (
    <div {...chip}>
      <Icon size={14} color={off ? 'color8' : 'color11'} strokeWidth={2.1} />
      {short ? <span {...chipValue}>{short}</span> : null}
    </div>
  )

  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className="tm-menu-trigger" aria-label={`${label}, ${value}`}>
        {chipNode}
      </UI.Menu.Trigger>
      {menuPopup({ side: 'top', children: (
        <UI.Menu.Group>
          <UI.Menu.GroupLabel className="tm-menu-label">{label}</UI.Menu.GroupLabel>
          <UI.Menu.RadioGroup
            value={selected === null ? undefined : String(selected)}
            onValueChange={(next) => {
              const item = items.find((candidate) => String(candidate) === next)
              if (item !== undefined && item !== selected) onSelect(item)
            }}
          >
            {items.map((item) => (
              <UI.Menu.RadioItem
                key={String(item)}
                value={String(item)}
                className="tm-menu-item"
                closeOnClick
              >
                {format(item)}
              </UI.Menu.RadioItem>
            ))}
          </UI.Menu.RadioGroup>
        </UI.Menu.Group>
      ) })}
    </UI.Menu.Root>
  )
}

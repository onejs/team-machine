import type { ReactNode } from 'react'
import { ChevronDown, type MessageSquare } from '~/interface/icons/lucide'
import { style } from 'one'
import * as UI from 'one/ui'
import { Android } from 'one/android'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { IS_ANDROID } from '~/features/tm/platform'
import { WorkspaceMenu } from './WorkspaceMenu'

const sectionColumn = style(column, { gap: 'var(--c-space-2)' })

const sectionText = style(textSize[2], {
  fontWeight: '600',
  color: 'var(--color10)',
})

const groupColumn = style(column, {
  borderRadius: 'var(--c-radius-4)',
  borderWidth: 1,
  borderColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.08))',
  backgroundColor: 'light-dark(#f8f8fa, #141519)',
  overflow: 'hidden',
  borderStyle: 'solid',
})

const segmentedRow = style(row, {
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.11))',
  borderRadius: 999,
  padding: 2,
  gap: 2,
  alignSelf: 'flex-start',
  // a pill too wide for its row scrolls rather than breaking onto a second line
  flexWrap: 'nowrap',
  overflowX: 'auto',
  scrollbarWidth: 'none',
  maxWidth: '100%',
  userSelect: 'none',
})
const stretchSegmentedRow = style(segmentedRow, {
  alignSelf: 'stretch',
  width: '100%',
})

const actionButtonText = style(textSize[2], { fontWeight: '500' })

const segment = style(column, {
  flexShrink: 0,
  whiteSpace: 'nowrap',
  border: 0,
  alignItems: 'center',
  justifyContent: 'center',
  padding: 'var(--c-space-1) var(--c-space-3)',
  borderRadius: 999,
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))',
  },
})
const stretchSegment = style(segment, { flex: 1, flexShrink: 1, minWidth: 0, padding: 'var(--c-space-1) var(--c-space-1-5)' })
const selectedSegment = style(segment, {
  backgroundColor: {
    default: 'light-dark(#ffffff, rgba(255, 255, 255, 0.16))',
    hover: 'light-dark(#ffffff, rgba(255, 255, 255, 0.19))',
  },
  boxShadow: '0 1px 3px rgba(0, 0, 0, 0.16), inset 0 0.5px 0 rgba(255, 255, 255, 0.24)',
})
const selectedStretchSegment = style(stretchSegment, {
  backgroundColor: {
    default: 'light-dark(#ffffff, rgba(255, 255, 255, 0.16))',
    hover: 'light-dark(#ffffff, rgba(255, 255, 255, 0.19))',
  },
  boxShadow: '0 1px 3px rgba(0, 0, 0, 0.16), inset 0 0.5px 0 rgba(255, 255, 255, 0.24)',
})

const actionButton = style(row, {
  alignItems: 'center',
  alignSelf: 'center',
  flexShrink: 0,
  gap: 'var(--c-space-1-5)',
  padding: 'var(--c-space-1-5) var(--c-space-3)',
  borderRadius: 'var(--c-radius-3)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.12), rgba(255, 255, 255, 0.12))',
  backgroundColor: {
    default: 'light-dark(#ffffff, #18191e)',
    hover: 'light-dark(#f3f3f5, #22232a)',
    active: 'light-dark(#e9e9ec, #2a2b33)',
  },
  boxShadow: '0 1px 2px rgba(0, 0, 0, 0.06)',
  userSelect: 'none',
})
const primaryActionButton = style(actionButton, {
  borderColor: 'var(--blue8)',
  backgroundColor: { default: 'var(--blue9)', hover: 'var(--blue10)', active: 'var(--blue11)' },
})

// the controls the web and macOS tabs share: a titled section, a rounded group
// of rows, a segmented choice and a labeled button.

export function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div {...sectionColumn}>
      <span {...sectionText}>
        {title}
      </span>
      {children}
    </div>
  )
}

export function Group({ children }: { children: ReactNode }) {
  return (
    <div {...groupColumn}>
      {children}
    </div>
  )
}

// a compose row takes its height from its content and its width from layout
const androidRow = { alignSelf: 'stretch', width: '100%' } as const

export function Segmented({
  options,
  value,
  onChange,
  stretch = false,
  iconsOnly = false,
  accessibilityLabel,
}: {
  options: readonly { value: string; label: string; icon?: typeof MessageSquare }[]
  value: string
  onChange: (value: string) => void
  stretch?: boolean
  // segments with an icon show it in place of the label
  iconsOnly?: boolean
  accessibilityLabel?: string
}) {
  // android picks with material's segmented buttons
  if (IS_ANDROID) {
    return (
      <Android.SingleChoiceSegmentedButtonRow accessibilityLabel={accessibilityLabel} style={androidRow}>
        {options.map((option) => (
          <Android.SegmentedButton key={option.value} selected={option.value === value} onClick={() => onChange(option.value)}>
            <Android.Text text={option.label} />
          </Android.SegmentedButton>
        ))}
      </Android.SingleChoiceSegmentedButtonRow>
    )
  }
  return (
    <UI.RadioGroup
      {...(stretch ? stretchSegmentedRow : segmentedRow)}
      aria-label={accessibilityLabel}
      value={value}
      onValueChange={onChange}
    >
      {options.map((option) => {
        const active = option.value === value
        const segmentStyle = stretch
          ? active ? selectedStretchSegment : stretchSegment
          : active ? selectedSegment : segment
        return (
          <UI.Radio.Root
            {...segmentStyle}
            style={iconsOnly && option.icon ? { paddingLeft: 'var(--c-space-2)', paddingRight: 'var(--c-space-2)' } : undefined}
            key={option.value}
            value={option.value}
            aria-label={option.label}
          >
            {iconsOnly && option.icon ? (
              <option.icon size={16} color={active ? 'color12' : 'color11'} />
            ) : (
              <span
                {...textSize[2]}
                style={{ fontWeight: active ? '600' : '400', color: active ? 'var(--color12)' : 'var(--color11)' }}
              >
                {option.label}
              </span>
            )}
          </UI.Radio.Root>
        )
      })}
    </UI.RadioGroup>
  )
}

const switchTrack = style(row, {
  width: 44,
  height: 26,
  borderRadius: 999,
  alignItems: 'center',
  paddingLeft: 3,
  paddingRight: 3,
  backgroundColor: 'var(--color6)',
  border: 0,
})
const enabledSwitchTrack = style(switchTrack, { backgroundColor: 'var(--blue9)' })
const switchThumb = style(column, { width: 20, height: 20, borderRadius: 999 })

export function Switch({
  label,
  checked,
  disabled = false,
  onCheckedChange,
}: {
  label: string
  checked: boolean
  disabled?: boolean
  onCheckedChange: (checked: boolean) => void
}) {
  return (
    <UI.Switch.Root
      {...(checked ? enabledSwitchTrack : switchTrack)}
      aria-label={label}
      checked={checked}
      disabled={disabled}
      onCheckedChange={onCheckedChange}
      style={{
        justifyContent: checked ? 'flex-end' : 'flex-start',
        opacity: disabled ? 0.5 : 1,
      }}
    >
      <UI.Switch.Thumb
        {...switchThumb}
        style={{ backgroundColor: 'var(--white)' }}
      />
    </UI.Switch.Root>
  )
}

const selectTrigger = style(row, fill, {
  minWidth: 0,
  height: 26,
  paddingInline: 8,
  borderRadius: 6,
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 6,
  userSelect: 'none',
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.04), rgba(255, 255, 255, 0.06))',
    hover: 'light-dark(rgba(0, 0, 0, 0.07), rgba(255, 255, 255, 0.1))',
    active: 'light-dark(rgba(0, 0, 0, 0.1), rgba(255, 255, 255, 0.13))',
  },
})
const selectStatic = style(row, fill, {
  minWidth: 0,
  height: 26,
  paddingInline: 8,
  alignItems: 'center',
  userSelect: 'none',
})
const selectValue = style(textSize[2], fill, singleLine, {
  color: 'var(--color12)',
  fontWeight: '500',
})

export function Select({
  label,
  options,
  value,
  onChange,
  disabled = false,
  testID,
}: {
  label: string
  options: readonly { value: string; label: string }[]
  value: string
  onChange: (value: string) => void
  disabled?: boolean
  testID?: string
}) {
  const current = options.find((option) => option.value === value) ?? options[0]
  const enabled = !disabled && options.length > 1
  if (!enabled) {
    return (
      <div {...selectStatic} data-testid={testID} aria-label={`${label} ${current?.label ?? ''}`}>
        <span {...selectValue}>{current?.label ?? ''}</span>
      </div>
    )
  }
  return (
    <WorkspaceMenu
      title={label}
      items={options.map((option) => ({ id: option.value, title: option.label, checked: option.value === value }))}
      onSelect={(next) => { if (next !== value) onChange(next) }}
    >
      <div {...selectTrigger} data-testid={testID} role="button" aria-label={`${label} ${current?.label ?? ''}`}>
        <span {...selectValue}>{current?.label ?? ''}</span>
        <ChevronDown size={13} color="color10" />
      </div>
    </WorkspaceMenu>
  )
}

export function ActionButton({
  label,
  primary,
  disabled = false,
  onPress,
  children,
}: {
  label: string
  primary?: boolean
  disabled?: boolean
  onPress: () => void
  systemImage?: string
  children?: ReactNode
}) {
  return (
    <UI.Button
      {...(primary ? primaryActionButton : actionButton)}
      disabled={disabled}
      aria-label={label}
      onClick={disabled ? undefined : onPress}
      style={disabled ? { opacity: 0.45 } : undefined}
    >
      {children}
      <span {...actionButtonText} style={{ color: primary ? 'var(--white)' : 'var(--color12)' }}>
        {label}
      </span>
    </UI.Button>
  )
}

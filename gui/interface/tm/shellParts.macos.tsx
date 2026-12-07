import type { ReactNode } from 'react'
import { style, systemColor } from 'one'
import { macOS } from 'one/macos'
import { column, textSize } from '~/interface/layout'

const sectionColumn = style(column, { gap: 8 })

const sectionText = style(textSize[2], {
  fontSize: 13,
  fontWeight: '600',
  color: systemColor.secondaryLabel,
})

const groupColumn = style(column, {
  borderRadius: 12,
  borderWidth: 0.5,
  borderColor: systemColor.separator,
  backgroundColor: 'light-dark(rgba(255, 255, 255, 0.62), rgba(255, 255, 255, 0.06))',
  overflow: 'hidden',
  borderStyle: 'solid',
})

const disabledSwitchWrap = style(column, { pointerEvents: 'none', opacity: 0.45 })
const selectWrap = style(column, { flex: 1, minWidth: 0 })
const selectControl = { width: '100%', height: 24 } as const

export function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div {...sectionColumn}>
      <span {...sectionText}>{title}</span>
      {children}
    </div>
  )
}

export function Group({ children }: { children: ReactNode }) {
  return <div {...groupColumn}>{children}</div>
}

export function Segmented({
  options,
  value,
  onChange,
  stretch = false,
  accessibilityLabel,
}: {
  options: readonly { value: string; label: string; icon?: unknown }[]
  value: string
  onChange: (value: string) => void
  stretch?: boolean
  // the native control always shows its labels
  iconsOnly?: boolean
  accessibilityLabel?: string
}) {
  const selectedIndex = Math.max(0, options.findIndex((option) => option.value === value))
  const approxWidth = Math.max(
    88,
    options.reduce((sum, option) => sum + Math.max(40, option.label.length * 7.5 + 20), 8),
  )
  return (
    <macOS.SegmentedControl
      accessibilityLabel={accessibilityLabel ?? 'Choose option'}
      controlRole="tabs"
      borderShape="capsule"
      distribution={stretch ? 'fillEqually' : 'fillProportionally'}
      labels={options.map((option) => option.label)}
      selectedIndex={selectedIndex}
      onChange={({ selectedIndex: nextIndex }: { selectedIndex: number }) => {
        const option = options[nextIndex]
        if (option && option.value !== value) onChange(option.value)
      }}
      style={stretch ? { width: '100%', height: 28 } : { width: approxWidth, height: 26 }}
    />
  )
}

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
  const selectedIndex = Math.max(0, options.findIndex((option) => option.value === value))
  return (
    <div {...selectWrap} data-testid={testID}>
      <macOS.PopUpButton
        accessibilityLabel={label}
        labels={options.map((option) => option.label)}
        selectedIndex={selectedIndex}
        disabled={disabled || options.length <= 1}
        onChange={({ selectedIndex: nextIndex }: { selectedIndex: number }) => {
          const option = options[nextIndex]
          if (option && option.value !== value) onChange(option.value)
        }}
        style={selectControl}
      />
    </div>
  )
}

export function ActionButton({
  label,
  primary,
  disabled = false,
  onPress,
  systemImage,
}: {
  label: string
  primary?: boolean
  disabled?: boolean
  onPress: () => void
  systemImage?: string
  children?: ReactNode
}) {
  return (
    <macOS.Button
      title={label}
      systemImage={systemImage}
      prominent={primary}
      disabled={disabled}
      onPress={onPress}
      style={{ minWidth: Math.max(68, label.length * 7.5 + (systemImage ? 38 : 24)), height: 24 }}
    />
  )
}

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
    <div {...(disabled ? disabledSwitchWrap : column)}>
      <macOS.Toggle
        accessibilityLabel={label}
        label=""
        isOn={checked}
        onIsOnChange={({ isOn }: { isOn: boolean }) => onCheckedChange(isOn)}
      />
    </div>
  )
}

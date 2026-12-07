import type { ReactNode } from 'react'
import { style, systemColor } from 'one'
import { iOS } from 'one/ios'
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
  accessibilityLabel,
}: {
  options: readonly { value: string; label: string; icon?: unknown }[]
  value: string
  onChange: (value: string) => void
  stretch?: boolean
  iconsOnly?: boolean
  accessibilityLabel?: string
}) {
  return (
    <iOS.Picker
      label={accessibilityLabel ?? 'Choose option'}
      selection={value}
      swiftStyle={{ pickerStyle: 'segmented' }}
      onSelectionChange={(next) => {
        if (typeof next === 'string' && next !== value) onChange(next)
      }}
    >
      {options.map((option) => (
        <iOS.Text key={option.value} text={option.label} swiftStyle={{ tag: option.value }} />
      ))}
    </iOS.Picker>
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
  return (
    <div data-testid={testID}>
      <iOS.Picker
        label={label}
        selection={value}
        swiftStyle={{ pickerStyle: 'menu', disabled: disabled || options.length <= 1 }}
        onSelectionChange={(next) => {
          if (typeof next === 'string' && next !== value) onChange(next)
        }}
      >
        {options.map((option) => (
          <iOS.Text key={option.value} text={option.label} swiftStyle={{ tag: option.value }} />
        ))}
      </iOS.Picker>
    </div>
  )
}

export function ActionButton({
  label,
  primary,
  disabled = false,
  onPress,
}: {
  label: string
  primary?: boolean
  disabled?: boolean
  onPress: () => void
  systemImage?: string
  children?: ReactNode
}) {
  return (
    <iOS.Button
      label={label}
      swiftStyle={{
        buttonStyle: primary ? 'borderedProminent' : 'bordered',
        disabled,
      }}
      onPress={onPress}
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
    <iOS.Toggle
      label={label}
      isOn={checked}
      swiftStyle={{ disabled }}
      onIsOnChange={onCheckedChange}
    />
  )
}

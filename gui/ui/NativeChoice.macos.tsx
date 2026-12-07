import { style, systemColor } from 'one'
import { macOS } from 'one/macos'
import { Children, Fragment, isValidElement, type ReactNode } from 'react'
import { column, fill, row, singleLine, text } from '~/interface/layout'
import type {
  NativeActionRowProps,
  NativeChoiceProps,
  NativeDisclosureProps,
  NativeFormProps,
  NativeNoteProps,
  NativePairProps,
  NativeSectionProps,
  NativeSliderProps,
  NativeTextFieldProps,
  NativeToggleProps,
} from '~/interface/tm/nativeChoiceTypes'

// the Mac create dialog is a grouped form like System Settings: rounded boxes in
// a light fill, hairline separators, the label leading and an AppKit control
// trailing. a choice too long for a segmented control is a pop-up button, as in
// every Mac settings form.
const SEGMENTED_MAX_OPTIONS = 4
const SEGMENTED_FORCE_MAX_OPTIONS = 5
const SEGMENTED_MAX_CHARS = 30
const ROW_MIN_HEIGHT = 38
const ROW_PX = 12

const choiceRow = style(row, {
  minHeight: ROW_MIN_HEIGHT,
  paddingLeft: ROW_PX,
  paddingRight: ROW_PX,
  paddingTop: 6,
  paddingBottom: 6,
  alignItems: 'center',
  gap: 10,
})

const disabledToggleHost = style(column, { pointerEvents: 'none', opacity: 0.45 })

const form = style(column, { gap: 14 })

const section = style(column, { gap: 6 })

const rowLabel = style(text, fill, singleLine, { minWidth: 0, fontSize: 13, color: systemColor.label })
const separator = style({ height: 1, marginLeft: ROW_PX, backgroundColor: systemColor.separator })
const sectionTitle = style(text, {
  fontSize: 13,
  fontWeight: '600',
  color: systemColor.secondaryLabel,
  paddingInline: 2,
})
const sectionFooter = style(text, {
  fontSize: 11,
  color: systemColor.tertiaryLabel,
  paddingInline: 2,
})
const sectionRows = style(column, {
  borderRadius: 10,
  backgroundColor: 'rgba(128, 128, 128, 0.1)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: systemColor.separator,
  overflow: 'hidden',
})
const textField = style(fill, {
  background: 'transparent',
  border: 0,
  padding: 0,
  fontFamily: 'inherit',
  fontSize: 13,
  color: systemColor.label,
})

function Row({ children }: { children: ReactNode }) {
  return <div {...choiceRow}>{children}</div>
}

function RowLabel({ children }: { children: ReactNode }) {
  return <span {...rowLabel}>{children}</span>
}

export function NativeChoice({ label, options, selection, onSelect, menu, segmented: forceSegmented }: NativeChoiceProps) {
  const offered = options.filter((option) => !option.disabled || option.value === selection)
  const selectedIndex = offered.findIndex((option) => option.value === selection)
  const maxOptions = forceSegmented ? SEGMENTED_FORCE_MAX_OPTIONS : SEGMENTED_MAX_OPTIONS
  const segmented =
    !menu &&
    offered.length > 1 &&
    offered.length <= maxOptions &&
    offered.reduce((sum, option) => sum + option.label.length, 0) <= SEGMENTED_MAX_CHARS
  const labels = offered.map((option) => option.label)
  const pick = (index: number) => {
    const option = offered[index]
    if (option && !option.disabled && option.value !== selection) onSelect(option.value)
  }
  return (
    <Row>
      {label ? <RowLabel>{label}</RowLabel> : null}
      {segmented ? (
        <macOS.SegmentedControl
          accessibilityLabel={label}
          controlRole="tabs"
          borderShape="capsule"
          style={{ flex: label ? 0 : 1, minWidth: label ? 220 : 0, height: 28 }}
          labels={labels}
          selectedIndex={selectedIndex}
          disabled={offered.every((option) => option.disabled)}
          onChange={({ selectedIndex: next }) => pick(next)}
        />
      ) : (
        <macOS.PopUpButton
          accessibilityLabel={label}
          style={label ? { minWidth: 160, height: 24 } : { flex: 1, height: 24 }}
          labels={labels}
          selectedIndex={selectedIndex}
          disabled={offered.every((option) => option.disabled)}
          onChange={({ selectedIndex: next }) => pick(next)}
        />
      )}
    </Row>
  )
}

export function NativeToggle({ label, isOn, disabled = false, onChange }: NativeToggleProps) {
  return (
    <Row>
      <RowLabel>{label}</RowLabel>
      <div {...(disabled ? disabledToggleHost : column)}>
        <macOS.Toggle label="" isOn={isOn} onIsOnChange={({ isOn: next }) => onChange(next)} />
      </div>
    </Row>
  )
}

export function NativeSlider(_props: NativeSliderProps): null {
  return null
}

export function NativeForm({ header, children }: NativeFormProps) {
  return (
    <div {...form}>
      {header ? <div {...column} style={{ height: header.height }}>{header.content}</div> : null}
      {children}
    </div>
  )
}

export function NativeSection({ title, footer, children }: NativeSectionProps) {
  // rows are separated by hairlines, so the section flattens fragments into its
  // own list of rows before placing them
  const rows = flattenRows(children)
  return (
    <div {...section}>
      {title ? <span {...sectionTitle}>{title}</span> : null}
      <div {...sectionRows}>
        {rows.map((item, index) => (
          <Fragment key={index}>
            {index > 0 ? <div {...separator} /> : null}
            {item}
          </Fragment>
        ))}
      </div>
      {footer ? <span {...sectionFooter}>{footer}</span> : null}
    </div>
  )
}

function flattenRows(children: ReactNode): ReactNode[] {
  return Children.toArray(children).flatMap((child) =>
    isValidElement<{ children?: ReactNode }>(child) && (child.type === Fragment || child.type === NativePair)
      ? flattenRows(child.props.children)
      : [child]
  )
}

// the roomy Mac form keeps each control on its own row.
export function NativePair({ children }: NativePairProps) {
  return <>{children}</>
}

export function NativeDisclosure({ label, summary, isExpanded, onExpandedChange, children }: NativeDisclosureProps) {
  return (
    <div {...column}>
      <div
        {...choiceRow}
        role="button"
        aria-expanded={isExpanded}
        onClick={() => onExpandedChange(!isExpanded)}
      >
        <RowLabel>{label}</RowLabel>
        {summary ? <span {...sectionFooter} style={{ fontSize: 12 }}>{summary}</span> : null}
        <span {...sectionFooter} style={{ fontSize: 12 }}>{isExpanded ? '▾' : '▸'}</span>
      </div>
      {isExpanded ? <div {...column}>{children}</div> : null}
    </div>
  )
}

export function NativeNote({ text }: NativeNoteProps) {
  return (
    <Row>
      <span {...sectionFooter} style={{ fontSize: 12 }}>{text}</span>
    </Row>
  )
}

export function NativeActionRow({ label, onPress }: NativeActionRowProps) {
  return (
    <div {...choiceRow} role="button" onClick={onPress}>
      <span {...rowLabel} style={{ color: systemColor.systemBlue, fontWeight: '600' }}>+ {label}</span>
    </div>
  )
}

export function NativeTextField({ prompt, text, onChange }: NativeTextFieldProps) {
  return (
    <Row>
      <input
        {...textField}
        value={text}
        onChange={(event) => onChange(event.currentTarget.value)}
        placeholder={prompt}
        autoCapitalize="none"
        autoCorrect="off"
      />
    </Row>
  )
}

import { memo } from 'react'
import { One, systemColor, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { ControlRow } from '~/interface/tm/mobile/next/ControlRow.native'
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

const Swift = iOS

// a segmented control only reads when every label fits its segment; past that
// the system squeezes and truncates them, so a long or wide row becomes a menu
// picker, which a Form lays out as a settings row (label leading, value trailing).
const SEGMENTED_MAX_OPTIONS = 4
const SEGMENTED_FORCE_MAX_OPTIONS = 6
const SEGMENTED_MAX_CHARS = 30
const SEGMENTED_FORCE_MAX_CHARS = 36
const NO_SELECTION = '__none__'

export const NativeChoice = memo(function NativeChoice({
  label,
  options,
  selection,
  onSelect,
  menu,
  segmented: forceSegmented,
  hideRowSeparators,
}: NativeChoiceProps) {
  // a disabled option cannot be offered by a SwiftUI Picker, so it drops out
  // unless it is the current choice the row has to show.
  const offered = options.filter((option) => !option.disabled || option.value === selection)
  const selected = offered.some((option) => option.value === selection) ? selection : undefined
  const allDisabled = offered.length > 0 && offered.every((option) => option.disabled)
  const maxOptions = forceSegmented ? SEGMENTED_FORCE_MAX_OPTIONS : SEGMENTED_MAX_OPTIONS
  const maxChars = forceSegmented ? SEGMENTED_FORCE_MAX_CHARS : SEGMENTED_MAX_CHARS
  const segmented =
    !menu &&
    offered.length > 1 &&
    offered.length <= maxOptions &&
    offered.reduce((sum, option) => sum + option.label.length, 0) <= maxChars &&
    selected !== undefined
  const pickerOptions = offered.map(({ value, label }) => ({ value, label }))
  if (selected === undefined) pickerOptions.unshift({ value: NO_SELECTION, label: 'Choose' })
  return (
    <Swift.Picker
      label={label ?? ''}
      selection={selected ?? NO_SELECTION}
      swiftStyle={{
        pickerStyle: segmented ? 'segmented' : 'menu',
        disabled: allDisabled,
        listRowSeparator: hideRowSeparators ? { visibility: 'hidden', edges: 'all' } : undefined,
      }}
      onSelectionChange={(value) => {
        if (value !== NO_SELECTION && value !== selected) onSelect(value)
      }}
    >
      {pickerOptions.map((option) => (
        <Swift.Text key={option.value} text={option.label} swiftStyle={{ tag: option.value }} />
      ))}
    </Swift.Picker>
  )
})

export const NativeToggle = memo(function NativeToggle({ label, isOn, disabled = false, onChange }: NativeToggleProps) {
  return <Swift.Toggle label={label} isOn={isOn} swiftStyle={{ disabled }} onIsOnChange={onChange} />
})

export const NativeSlider = memo(function NativeSlider({ label, valueLabel, value, min, max, step, minLabel, maxLabel, onChange }: NativeSliderProps) {
  return (
    <Swift.VStack spacing={8}>
      <Swift.LabeledContent label={label}>
        <Swift.Text text={valueLabel} />
      </Swift.LabeledContent>
      <Swift.Slider
        value={value}
        onValueChange={onChange}
        in={[min, max]}
        step={step}
        minimumValueLabel={minLabel}
        maximumValueLabel={maxLabel}
        swiftStyle={{ paddingLeading: 8, paddingTrailing: 8 }}
      />
    </Swift.VStack>
  )
})

// use a list so the header can sit on the sheet and scroll with the form rows.
export function NativeForm({ plain, top, header, children, disabled }: NativeFormProps & { disabled?: boolean }) {
  return (
    <Swift.List
      listStyle={plain ? 'plain' : 'insetGrouped'}
      style={{ flex: 1 }}
      swiftStyle={{
        disabled,
        contentMarginsWithEdgesAndLengthAndPlacement: { edges: 'top', length: plain ? 0 : 4, placement: 'scrollContent' },
        listSectionSpacingWithCGFloat: top ? 6 : undefined,
      }}
    >
      {top ? <ControlRow footer={top.footer}>{top.content}</ControlRow> : null}
      {header ? (
        <Swift.Section swiftStyle={{
          listRowInsets: { edges: 'vertical', length: 0 },
          listSectionSpacingWithCGFloat: plain ? 0 : undefined,
          listRowSeparator: plain ? { visibility: 'hidden', edges: 'all' } : undefined,
        }}>
          <Swift.ViewSlot name="listRowBackground">
            <Swift.Slot height={header.height}>{header.content}</Swift.Slot>
            <Swift.ViewSlot.Content>
              <Swift.Spacer />
            </Swift.ViewSlot.Content>
          </Swift.ViewSlot>
        </Swift.Section>
      ) : null}
      {children}
    </Swift.List>
  )
}

export function NativeSection({ title, footer, hideRowSeparators, children }: NativeSectionProps) {
  return (
    <Swift.Section
      title={title ?? ''}
      footer={footer ?? ''}
      swiftStyle={{
        listSectionSpacingWithListSectionSpacing: 'compact',
        listRowSeparator: hideRowSeparators ? { visibility: 'hidden', edges: 'all' } : undefined,
        listRowInsets: hideRowSeparators ? { edges: 'vertical', length: 3 } : undefined,
      }}
    >
      {children}
    </Swift.Section>
  )
}

// two short controls sharing one row, each taking half of it.
export function NativePair({ children }: NativePairProps) {
  return (
    <Swift.HStack spacing={12}>
      <Swift.HStack swiftStyle={PAIR_HALF}>{children[0]}</Swift.HStack>
      <Swift.Divider />
      <Swift.HStack swiftStyle={PAIR_HALF}>{children[1]}</Swift.HStack>
    </Swift.HStack>
  )
}

const PAIR_HALF = {
  frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
    minWidth: null,
    idealWidth: null,
    maxWidth: Infinity,
    minHeight: null,
    idealHeight: null,
    maxHeight: null,
    alignment: 'leading',
  },
} as const

export function NativeTextField({ prompt, text, onChange }: NativeTextFieldProps) {
  return (
    <Swift.TextField
      text={text}
      onTextChange={onChange}
      prompt={prompt}
      swiftStyle={{ textInputAutocapitalization: 'never', autocorrectionDisabled: true }}
    />
  )
}

export function NativeDisclosure({ label, summary, isExpanded, onExpandedChange, children }: NativeDisclosureProps) {
  return (
    <Swift.DisclosureGroup
      label={summary ? `${label}, ${summary}` : label}
      isExpanded={isExpanded}
      onIsExpandedChange={onExpandedChange}
    >
      {children}
    </Swift.DisclosureGroup>
  )
}

export function NativeNote({ text, warning, multiline }: NativeNoteProps) {
  return (
    <Swift.Text
      text={text}
      swiftStyle={{
        fontSize: 13,
        foregroundStyle: warning ? systemColor.systemOrange : systemColor.secondaryLabel,
        lineLimitWithOptionalInt: multiline ? undefined : 2,
      }}
    />
  )
}

export function NativeActionRow({ label, systemImage, onPress }: NativeActionRowProps) {
  return (
    <Swift.Button
      onPress={() => {
        void One.Haptics.selection()
        onPress()
      }}
    >
      <Swift.HStack alignment="center" spacing={6}>
        {systemImage ? (
          <Swift.Image
            systemName={systemImage as SFSymbolName}
            swiftStyle={{ fontSize: 14, fontWeight: 'semibold', foregroundStyle: systemColor.systemBlue }}
          />
        ) : null}
        <Swift.Text
          text={label}
          swiftStyle={{ fontSize: 15, fontWeight: 'medium', foregroundStyle: systemColor.systemBlue }}
        />
      </Swift.HStack>
    </Swift.Button>
  )
}

// the iOS sheet's navigation bar carries cancel and confirm (NativeFormSheet.ios.tsx)

import * as UI from 'one/ui'
import { useId, useRef, type KeyboardEvent, type ReactNode } from 'react'
import { ChevronDown, ChevronRight } from '~/interface/icons/lucide'
import { DialogField } from './DialogField'
import type {
  NativeActionRowProps,
  NativeChoiceOption,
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
import '../interface/tm/formControls.web.css'
import '../interface/tm/one-ui-menu.css'

// the web form inside dialogs: a label column and a control column, with the
// same choice rule as the Mac (NativeChoice.macos.tsx): a short choice is a
// segmented control, anything longer is a select menu.
const SEGMENTED_MAX_OPTIONS = 4
const SEGMENTED_FORCE_MAX_OPTIONS = 5
const SEGMENTED_MAX_CHARS = 30

function NativeFormRow({ label, compact, children }: { label?: string; compact?: boolean; children: ReactNode }) {
  return (
    <div className="tm-form-row" data-compact={compact ? '' : undefined}>
      <span className="tm-form-label">{label}</span>
      <div className="tm-form-control">{children}</div>
    </div>
  )
}

export function NativeChoice({ label, options, selection, onSelect, menu, showDisabled, segmented: forceSegmented }: NativeChoiceProps) {
  const offered = showDisabled ? options : options.filter((option) => !option.disabled || option.value === selection)
  const maxOptions = forceSegmented ? SEGMENTED_FORCE_MAX_OPTIONS : SEGMENTED_MAX_OPTIONS
  const segmented =
    !menu &&
    offered.length > 1 &&
    offered.length <= maxOptions &&
    offered.reduce((sum, option) => sum + option.label.length, 0) <= SEGMENTED_MAX_CHARS
  const pick = (value: string) => {
    if (value !== selection) onSelect(value)
  }
  return (
    <NativeFormRow label={label}>
      {segmented ? (
        <Segmented label={label} options={offered} selection={selection} onSelect={pick} />
      ) : (
        <Select label={label} options={offered} selection={selection} onSelect={pick} />
      )}
    </NativeFormRow>
  )
}

type ChoiceControlProps = {
  label?: string
  options: NativeChoiceOption[]
  selection?: string
  onSelect: (value: string) => void
}

// a trigger drawn like the dialog's fields that opens a menu of the options,
// with a check on the chosen one. arrow keys open it and move through it.
function Select({ label, options, selection, onSelect }: ChoiceControlProps) {
  const selected = options.find((option) => option.value === selection)
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className="tm-select" aria-label={label} disabled={options.length === 0}>
        <span className="tm-select-value">{selected?.label ?? 'None'}</span>
        <ChevronDown size={13} color="color10" />
      </UI.Menu.Trigger>
      <UI.Menu.Popup className="tm-menu tm-select-menu">
        <UI.Menu.RadioGroup value={selection} onValueChange={onSelect}>
          {options.map((option) => (
            <UI.Menu.RadioItem
              key={option.value}
              value={option.value}
              disabled={option.disabled}
              className="tm-menu-item"
              closeOnClick
            >
              {option.label}
              {option.subtitle ? (
                <UI.Menu.ItemSubtitle className="tm-menu-subtitle">{option.subtitle}</UI.Menu.ItemSubtitle>
              ) : null}
            </UI.Menu.RadioItem>
          ))}
        </UI.Menu.RadioGroup>
      </UI.Menu.Popup>
    </UI.Menu.Root>
  )
}

// one tab stop; arrow keys move the choice like a radio group. a row too wide
// for its column wraps rather than clipping.
function Segmented({ label, options, selection, onSelect }: ChoiceControlProps) {
  const buttons = useRef<(HTMLButtonElement | null)[]>([])
  const enabled = options.filter((option) => !option.disabled)
  const focusIndex = Math.max(0, options.findIndex((option) => option.value === selection))
  const move = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.key === 'ArrowRight' || event.key === 'ArrowDown' ? 1
      : event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? -1 : 0
    if (!step || !enabled.length) return
    event.preventDefault()
    const at = enabled.findIndex((option) => option.value === selection)
    const next = enabled[(at + step + enabled.length) % enabled.length]
    onSelect(next.value)
    buttons.current[options.indexOf(next)]?.focus()
  }
  return (
    <div className="tm-segmented" role="radiogroup" aria-label={label} onKeyDown={move}>
      {options.map((option, index) => {
        const checked = option.value === selection
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            className="tm-segment"
            ref={(button) => {
              buttons.current[index] = button
            }}
            aria-checked={checked}
            disabled={option.disabled}
            tabIndex={index === focusIndex ? 0 : -1}
            onClick={() => onSelect(option.value)}
          >
            {option.label}
          </button>
        )
      })}
    </div>
  )
}

export function NativeToggle({ label, isOn, disabled = false, onChange }: NativeToggleProps) {
  return (
    <NativeFormRow>
      <label className="tm-check-row" data-disabled={disabled ? '' : undefined}>
        <input
          type="checkbox"
          className="tm-check"
          checked={isOn}
          disabled={disabled}
          onChange={(event) => onChange(event.currentTarget.checked)}
        />
        <span className="tm-check-label">{label}</span>
      </label>
    </NativeFormRow>
  )
}

export function NativeSlider({ label, valueLabel, value, min, max, step, onChange }: NativeSliderProps) {
  return (
    <NativeFormRow label={label}>
      <div className="tm-slider">
        <input
          type="range"
          aria-label={label}
          min={min}
          max={max}
          step={step}
          value={value}
          onChange={(event) => onChange(Number(event.currentTarget.value))}
        />
        <span className="tm-form-note">{valueLabel}</span>
      </div>
    </NativeFormRow>
  )
}

export function NativeForm({ header, children }: NativeFormProps) {
  return (
    <div className="tm-form">
      {header ? <div style={{ height: header.height }}>{header.content}</div> : null}
      {children}
    </div>
  )
}

export function NativeSection({ title, footer, children }: NativeSectionProps) {
  return (
    <div className="tm-form-section">
      {title ? <span className="tm-form-section-title">{title}</span> : null}
      {children}
      {footer ? <NativeFormRow compact><span className="tm-form-note">{footer}</span></NativeFormRow> : null}
    </div>
  )
}

// the web form has room for each control on its own row
export function NativePair({ children }: NativePairProps) {
  return <>{children}</>
}

export function NativeTextField({ prompt, text, onChange }: NativeTextFieldProps) {
  return (
    <NativeFormRow>
      <DialogField>
        <input
          className="tm-form-input"
          aria-label={prompt}
          value={text}
          placeholder={prompt}
          autoCapitalize="none"
          autoCorrect="off"
          onChange={(event) => onChange(event.currentTarget.value)}
        />
      </DialogField>
    </NativeFormRow>
  )
}

export function NativeDisclosure({ label, summary, isExpanded, onExpandedChange, children }: NativeDisclosureProps) {
  const bodyId = useId()
  return (
    <div className="tm-form-section">
      <button
        type="button"
        className="tm-disclosure"
        aria-expanded={isExpanded}
        aria-controls={bodyId}
        onClick={() => onExpandedChange(!isExpanded)}
      >
        <ChevronRight size={13} color="color10" />
        <span className="tm-disclosure-label">{label}</span>
        {summary && !isExpanded ? <span className="tm-disclosure-summary">{summary}</span> : null}
      </button>
      {isExpanded ? <div id={bodyId} className="tm-form-section">{children}</div> : null}
    </div>
  )
}

export function NativeNote({ text }: NativeNoteProps) {
  return (
    <NativeFormRow compact>
      <span className="tm-form-note">{text}</span>
    </NativeFormRow>
  )
}

export function NativeActionRow({ label, onPress }: NativeActionRowProps) {
  return (
    <NativeFormRow>
      <button type="button" className="tm-form-action" onClick={onPress}>
        + {label}
      </button>
    </NativeFormRow>
  )
}

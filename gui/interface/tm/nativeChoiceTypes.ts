import type { ReactNode } from 'react'

// subtitle: a second line in the web menu, such as a group's members
export type NativeChoiceOption = { value: string; label: string; subtitle?: ReactNode; disabled?: boolean }

export type NativeChoiceProps = {
  label?: string
  options: NativeChoiceOption[]
  selection?: string
  onSelect: (value: string) => void
  // a form row keeps its label: a segmented control drops it there.
  menu?: boolean
  showDisabled?: boolean
  // keep compact multi-step ladders (e.g. 5 effort steps) segmented when labels fit.
  segmented?: boolean
  hideRowSeparators?: boolean
}

export type NativeDisclosureProps = {
  label: string
  summary?: string
  isExpanded: boolean
  onExpandedChange: (isExpanded: boolean) => void
  children: ReactNode
}

export type NativeNoteProps = {
  text: string
  warning?: boolean
  multiline?: boolean
}

export type NativeActionRowProps = {
  label: string
  systemImage?: string
  onPress: () => void
}

export type NativeToggleProps = {
  label: string
  isOn: boolean
  disabled?: boolean
  onChange: (isOn: boolean) => void
}

export type NativeSliderProps = {
  label: string
  valueLabel: string
  value: number
  min: number
  max: number
  step: number
  minLabel: string
  maxLabel: string
  onChange: (value: number) => void
}

export type NativeFormProps = {
  plain?: boolean
  top?: { content: ReactNode; footer?: string }
  header?: { height: number; content: ReactNode }
  children: ReactNode
}

// exactly two controls, laid side by side in one row.
export type NativePairProps = { children: [ReactNode, ReactNode] }
export type NativeSectionProps = { title?: string; footer?: string; hideRowSeparators?: boolean; children: ReactNode }


export type NativeTextFieldProps = {
  prompt: string
  text: string
  onChange: (text: string) => void
}

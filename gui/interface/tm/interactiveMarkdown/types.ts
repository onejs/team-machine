export const SHARE_MARKDOWN_COMPONENT_NAMES = [
  'SingleChoice',
  'YesNo',
  'MultiSelect',
  'MultiSelectGrid',
  'Option',
  'List',
  'Grid',
  'Task',
  'Session',
  'Machine',
  'ImageGallery',
  'Image',
  'Chart',
  'Bar',
  'Series',
  'Flow',
  'Node',
  'Edge',
  'MetricGrid',
  'Metric',
  'Diff',
  'EditorialShapes',
] as const

export type ShareMarkdownComponentName = (typeof SHARE_MARKDOWN_COMPONENT_NAMES)[number]

export type ShareItemSize = 'compact' | 'list' | 'card'

export type ShareAnswerValue = string | string[] | boolean | null

export type ShareAnswerData = {
  readonly version: 1
  readonly shareDigest: string
  readonly answers: Readonly<Record<string, ShareAnswerValue>>
  readonly note?: string
}

export type PickerKind = 'single' | 'yesno' | 'multi'

export type PickerOptionMeta = {
  readonly value: string
  readonly label?: string
}

export type PickerRegistration = {
  readonly id: string
  readonly kind: PickerKind
  readonly prompt?: string
  readonly required?: boolean
  readonly min?: number
  readonly max?: number
  readonly yesLabel?: string
  readonly noLabel?: string
  readonly options: readonly PickerOptionMeta[]
}

'use client'

import { One, style, systemColor } from 'one'
import {
  Children,
  Fragment,
  isValidElement,
  useCallback,
  useEffect,
  useMemo,
  type ReactNode,
} from 'react'
import { Check } from '~/interface/icons/lucide'
import { column, row, singleLine, textSize } from '~/interface/layout'
import {
  ContainerLayoutProvider,
  PickerContextProvider,
  useContainerLayout,
  usePickerOption,
  useShareForm,
} from './ShareFormContext'
import type { PickerOptionMeta, ShareItemSize } from './types'

const pickerBlock = style(column, {
  gap: 4,
  marginTop: 10,
  marginBottom: 14,
  width: '100%',
})

const pickerHeader = style(row, {
  alignItems: 'baseline',
  justifyContent: 'space-between',
  gap: 8,
  paddingBottom: 4,
})

const pickerPrompt = style(textSize[2], {
  fontSize: 13,
  lineHeight: '18px',
  fontWeight: '600',
  color: 'var(--color10)',
})

const pickerHint = style(textSize[1], {
  fontSize: 12,
  lineHeight: '16px',
  color: 'var(--color8)',
  fontVariant: 'tabular-nums',
})

const listStack = style(column, {
  width: '100%',
  borderWidth: 0,
  borderTopWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderTopColor: 'var(--color4)',
})

const listRowDivider = style(column, {
  width: '100%',
  borderWidth: 0,
  borderBottomWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderBottomColor: 'var(--color4)',
})

const gridContainer = style(column, {
  display: 'grid',
  gap: 8,
  width: '100%',
})

const yesNoRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 12,
  paddingTop: 10,
  paddingBottom: 10,
  marginTop: 6,
  marginBottom: 8,
  borderWidth: 0,
  borderTopWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderTopColor: 'var(--color4)',
  borderBottomWidth: 'var(--hairline)',
  borderBottomColor: 'var(--color4)',
  width: '100%',
})

const yesNoPrompt = style(textSize[3], {
  fontSize: 15,
  lineHeight: '20px',
  fontWeight: '500',
  color: 'var(--color12)',
  flex: 1,
  minWidth: 0,
})

const yesNoTrack = style(row, {
  alignItems: 'center',
  padding: 2,
  borderRadius: 9,
  backgroundColor: 'var(--color3)',
  flexShrink: 0,
})

const yesNoSegment = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  minWidth: 52,
  paddingTop: 5,
  paddingBottom: 5,
  paddingLeft: 12,
  paddingRight: 12,
  borderRadius: 7,
})

const yesNoLabel = style(textSize[2], singleLine, {
  fontSize: 13,
  lineHeight: '16px',
  fontWeight: '600',
})

const optionRow = style(row, {
  alignItems: 'center',
  gap: 10,
  paddingTop: 10,
  paddingBottom: 10,
  width: '100%',
  opacity: { default: 1, active: 0.55 },
})

const optionCompactRow = style(optionRow, {
  paddingTop: 7,
  paddingBottom: 7,
  gap: 8,
})

const optionGridTile = style(column, {
  gap: 4,
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 12,
  paddingRight: 12,
  borderRadius: 10,
  backgroundColor: 'var(--color2)',
  width: '100%',
  height: '100%',
  opacity: { default: 1, active: 0.7 },
})

const checkCircle = style(row, {
  width: 20,
  height: 20,
  borderRadius: 10,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  borderWidth: 1.5,
  borderStyle: 'solid',
})

const optionBody = style(column, {
  flex: 1,
  minWidth: 0,
  gap: 2,
})

const optionTitleRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 8,
})

const optionTitle = style(textSize[3], {
  fontSize: 15,
  lineHeight: '20px',
  fontWeight: '400',
  color: 'var(--color12)',
  flex: 1,
  minWidth: 0,
})

const optionDetail = style(textSize[2], {
  fontSize: 13,
  lineHeight: '17px',
  color: 'var(--color9)',
})

const optionBadgeText = style(textSize[1], singleLine, {
  fontSize: 12,
  lineHeight: '16px',
  fontWeight: '500',
  color: 'var(--color9)',
  flexShrink: 0,
})

function parseBoolProp(value: boolean | string | undefined): boolean {
  if (typeof value === 'boolean') return value
  if (typeof value === 'string') return value === 'true' || value === 'yes' || value === '1'
  return false
}

function parseNumberProp(value: number | string | undefined): number | undefined {
  if (typeof value === 'number' && Number.isFinite(value)) return value
  if (typeof value === 'string' && value.trim()) {
    const parsed = Number(value)
    if (Number.isFinite(parsed)) return parsed
  }
  return undefined
}

function flattenChildren(children: ReactNode): ReactNode[] {
  const result: ReactNode[] = []
  Children.forEach(children, (child) => {
    if (child == null || typeof child === 'boolean') return
    if (typeof child === 'string' && !child.trim()) return
    if (isValidElement<{ children?: ReactNode }>(child) && child.type === Fragment) {
      result.push(...flattenChildren(child.props.children))
      return
    }
    result.push(child)
  })
  return result
}

function NativeListRows({ children }: { children?: ReactNode }) {
  const items = flattenChildren(children)
  return (
    <div {...listStack}>
      {items.map((child, index) => (
        <div key={index} {...listRowDivider}>
          {child}
        </div>
      ))}
    </div>
  )
}

function GridColumns({
  columns,
  children,
}: {
  columns: number
  children?: ReactNode
}) {
  return (
    <div {...gridContainer} style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}>
      {flattenChildren(children)}
    </div>
  )
}

function usePickerBinding(props: {
  id: string
  kind: 'single' | 'multi'
  prompt?: string
  size: ShareItemSize
  inGrid?: boolean
  required?: boolean
  min?: number
  max?: number
}) {
  const form = useShareForm()
  const { id, kind, prompt, size, inGrid = false, required, min, max } = props
  const registerPicker = form?.registerPicker
  const unregisterPicker = form?.unregisterPicker
  const registerFormOption = form?.registerOption
  const unregisterFormOption = form?.unregisterOption

  useEffect(() => {
    registerPicker?.({ id, kind, prompt, required, min, max })
  }, [id, kind, max, min, prompt, registerPicker, required])
  useEffect(() => () => unregisterPicker?.(id), [id, unregisterPicker])

  const value = form?.answers[id]
  const pickerMeta = form?.pickers.find((item) => item.id === id)
  const readOnly = form?.readOnly ?? true

  const isSelected = useCallback(
    (optionValue: string) => {
      if (kind === 'multi') {
        return Array.isArray(value) && value.includes(optionValue)
      }
      return value === optionValue
    },
    [kind, value],
  )

  const select = useCallback(
    (optionValue: string) => {
      if (!form || readOnly) return
      void One.Haptics.selection()
      if (kind === 'multi') {
        form.toggleMultiOption(id, optionValue, max)
      } else {
        form.setAnswer(id, value === optionValue ? null : optionValue)
      }
    },
    [form, id, kind, max, readOnly, value],
  )

  const registerOption = useCallback(
    (option: PickerOptionMeta) => {
      registerFormOption?.(id, option)
    },
    [id, registerFormOption],
  )

  const unregisterOption = useCallback(
    (optionValue: string) => {
      unregisterFormOption?.(id, optionValue)
    },
    [id, unregisterFormOption],
  )

  const contextValue = useMemo(
    () => ({
      pickerId: id,
      kind,
      size,
      inGrid,
      readOnly,
      max,
      isSelected,
      select,
      registerOption,
      unregisterOption,
    }),
    [id, inGrid, isSelected, kind, max, readOnly, registerOption, select, size, unregisterOption],
  )

  const selectedCount = kind === 'multi' ? (Array.isArray(value) ? value.length : 0) : value ? 1 : 0
  const totalCount = pickerMeta?.options.length ?? 0

  return { contextValue, selectedCount, totalCount, readOnly }
}

export function SingleChoice({
  id,
  prompt,
  size = 'list',
  required,
  children,
}: {
  id: string
  prompt?: string
  size?: ShareItemSize
  required?: boolean | string
  children?: ReactNode
}) {
  const { contextValue } = usePickerBinding({
    id,
    kind: 'single',
    prompt,
    size,
    required: parseBoolProp(required),
  })

  return (
    <PickerContextProvider value={contextValue}>
      <div {...pickerBlock} data-testid={`share-picker-single:${id}`}>
        {prompt ? (
          <div {...pickerHeader}>
            <span {...pickerPrompt}>{prompt}</span>
          </div>
        ) : null}
        <NativeListRows>{children}</NativeListRows>
      </div>
    </PickerContextProvider>
  )
}

export function MultiSelect({
  id,
  prompt,
  size = 'list',
  min,
  max,
  required,
  children,
}: {
  id: string
  prompt?: string
  size?: ShareItemSize
  min?: number | string
  max?: number | string
  required?: boolean | string
  children?: ReactNode
}) {
  const { contextValue, selectedCount, totalCount } = usePickerBinding({
    id,
    kind: 'multi',
    prompt,
    size,
    required: parseBoolProp(required),
    min: parseNumberProp(min),
    max: parseNumberProp(max),
  })

  return (
    <PickerContextProvider value={contextValue}>
      <div {...pickerBlock} data-testid={`share-picker-multi:${id}`}>
        {prompt || totalCount > 0 ? (
          <div {...pickerHeader}>
            <span {...pickerPrompt}>{prompt ?? ''}</span>
            {totalCount > 0 ? (
              <span {...pickerHint}>{`${selectedCount}/${totalCount}`}</span>
            ) : null}
          </div>
        ) : null}
        <NativeListRows>{children}</NativeListRows>
      </div>
    </PickerContextProvider>
  )
}

export function MultiSelectGrid({
  id,
  prompt,
  columns = 2,
  size = 'card',
  min,
  max,
  required,
  children,
}: {
  id: string
  prompt?: string
  columns?: number | string
  size?: ShareItemSize
  min?: number | string
  max?: number | string
  required?: boolean | string
  children?: ReactNode
}) {
  const colCount = parseNumberProp(columns) === 3 ? 3 : 2
  const { contextValue, selectedCount, totalCount } = usePickerBinding({
    id,
    kind: 'multi',
    prompt,
    size,
    inGrid: true,
    required: parseBoolProp(required),
    min: parseNumberProp(min),
    max: parseNumberProp(max),
  })

  return (
    <PickerContextProvider value={contextValue}>
      <div {...pickerBlock} data-testid={`share-picker-grid:${id}`}>
        {prompt || totalCount > 0 ? (
          <div {...pickerHeader}>
            <span {...pickerPrompt}>{prompt ?? ''}</span>
            {totalCount > 0 ? (
              <span {...pickerHint}>{`${selectedCount}/${totalCount}`}</span>
            ) : null}
          </div>
        ) : null}
        <GridColumns columns={colCount}>{children}</GridColumns>
      </div>
    </PickerContextProvider>
  )
}

export function YesNo({
  id,
  prompt,
  yes = 'Yes',
  no = 'No',
  size = 'card',
  required,
  children,
}: {
  id: string
  prompt?: string
  yes?: string
  no?: string
  size?: ShareItemSize
  required?: boolean | string
  children?: ReactNode
}) {
  const form = useShareForm()
  const isRequired = parseBoolProp(required)
  const registerPicker = form?.registerPicker
  const unregisterPicker = form?.unregisterPicker

  useEffect(() => {
    registerPicker?.({
      id,
      kind: 'yesno',
      prompt,
      required: isRequired,
      yesLabel: yes,
      noLabel: no,
    })
  }, [id, isRequired, no, prompt, registerPicker, yes])
  useEffect(() => () => unregisterPicker?.(id), [id, unregisterPicker])

  const value = form?.answers[id]
  const readOnly = form?.readOnly ?? true
  const selected = typeof value === 'boolean' ? value : null

  return (
    <div {...column} style={{ width: '100%' }} data-testid={`share-picker-yesno:${id}`}>
      {children ? (
        <ContainerLayoutProvider size={size}><div>{children}</div></ContainerLayoutProvider>
      ) : null}
      <div {...yesNoRow}>
        {prompt ? <span {...yesNoPrompt}>{prompt}</span> : <div style={{ flex: 1 }} />}
        <div {...yesNoTrack}>
          <div
            {...yesNoSegment}
            role="button"
            aria-pressed={selected === true}
            aria-disabled={readOnly}
            data-testid={`share-yesno:${id}:yes`}
            onClick={() => {
              if (!readOnly) {
                void One.Haptics.selection()
                form?.setAnswer(id, selected === true ? null : true)
              }
            }}
            style={{
              backgroundColor: selected === true ? 'var(--color1)' : 'transparent',
              opacity: readOnly && selected !== true ? 0.45 : 1,
            }}
          >
            <span
              {...yesNoLabel}
              style={{ color: selected === true ? systemColor.systemBlue : 'var(--color10)' }}
            >
              {yes}
            </span>
          </div>
          <div
            {...yesNoSegment}
            role="button"
            aria-pressed={selected === false}
            aria-disabled={readOnly}
            data-testid={`share-yesno:${id}:no`}
            onClick={() => {
              if (!readOnly) {
                void One.Haptics.selection()
                form?.setAnswer(id, selected === false ? null : false)
              }
            }}
            style={{
              backgroundColor: selected === false ? 'var(--color1)' : 'transparent',
              opacity: readOnly && selected !== false ? 0.45 : 1,
            }}
          >
            <span
              {...yesNoLabel}
              style={{ color: selected === false ? systemColor.systemBlue : 'var(--color10)' }}
            >
              {no}
            </span>
          </div>
        </div>
      </div>
    </div>
  )
}

export function Option({
  value,
  label,
  detail,
  badge,
}: {
  value: string
  label?: string
  detail?: string
  badge?: string
}) {
  const displayLabel = label ?? value
  const picker = usePickerOption(value, displayLabel)
  const layout = useContainerLayout()

  const selected = picker ? picker.isSelected(value) : false
  const size = picker?.size ?? layout?.size ?? 'list'
  const inGrid = picker?.inGrid ?? layout?.inGrid ?? false
  const readOnly = picker?.readOnly ?? true
  const isSingle = picker?.kind === 'single'

  if (inGrid) {
    return (
      <div
        {...optionGridTile}
        role={picker ? 'button' : undefined}
        aria-pressed={picker ? selected : undefined}
        aria-disabled={readOnly}
        data-testid={`share-option:${value}`}
        onClick={() => {
          if (picker && !readOnly) picker.select(value)
        }}
        style={{
          outline: selected ? `1.5px solid ${systemColor.systemBlue}` : undefined,
          opacity: readOnly && picker && !selected ? 0.45 : 1,
        }}
      >
        <div {...optionTitleRow}>
          <span {...optionTitle} style={{ fontWeight: selected ? '600' : '500' }}>
            {displayLabel}
          </span>
          {picker && selected ? <Check size={15} color={systemColor.systemBlue} strokeWidth={2.5} /> : null}
        </div>
        {detail ? <span {...optionDetail}>{detail}</span> : null}
        {badge ? <span {...optionBadgeText}>{badge}</span> : null}
      </div>
    )
  }

  return (
    <div
      {...(size === 'compact' ? optionCompactRow : optionRow)}
      role={picker ? 'button' : undefined}
      aria-pressed={picker ? selected : undefined}
      aria-disabled={readOnly}
      data-testid={`share-option:${value}`}
      onClick={() => {
        if (picker && !readOnly) picker.select(value)
      }}
      style={{
        opacity: readOnly && picker && !selected ? 0.45 : 1,
      }}
    >
      {picker && !isSingle ? (
        <div
          {...checkCircle}
          style={{
            backgroundColor: selected ? systemColor.systemBlue : 'transparent',
            borderColor: selected ? systemColor.systemBlue : 'var(--color6)',
          }}
        >
          {selected ? <Check size={12} color="#ffffff" strokeWidth={3} /> : null}
        </div>
      ) : null}
      <div {...optionBody}>
        <div {...optionTitleRow}>
          <span {...optionTitle} style={{ fontWeight: selected ? '600' : '400' }}>
            {displayLabel}
          </span>
          {badge ? <span {...optionBadgeText}>{badge}</span> : null}
        </div>
        {detail ? <span {...optionDetail}>{detail}</span> : null}
      </div>
      {picker && isSingle && selected ? (
        <Check size={16} color={systemColor.systemBlue} strokeWidth={2.5} />
      ) : null}
    </div>
  )
}

export function List({
  size = 'list',
  children,
}: {
  size?: ShareItemSize
  children?: ReactNode
}) {
  return (
    <ContainerLayoutProvider size={size}>
      <div {...pickerBlock} data-testid="share-list">
        <NativeListRows>{children}</NativeListRows>
      </div>
    </ContainerLayoutProvider>
  )
}

export function Grid({
  columns = 2,
  size = 'card',
  children,
}: {
  columns?: number | string
  size?: ShareItemSize
  children?: ReactNode
}) {
  const colCount = parseNumberProp(columns) === 3 ? 3 : 2
  return (
    <ContainerLayoutProvider size={size} inGrid>
      <div {...pickerBlock} data-testid="share-grid">
        <GridColumns columns={colCount}>{children}</GridColumns>
      </div>
    </ContainerLayoutProvider>
  )
}

import { memo, useCallback, useImperativeHandle, useLayoutEffect, useRef, useState } from 'react'
import type { JSX } from 'one/jsx'
import { useSize } from '~/interface/useSize'
import { getComposerDraft, subscribeComposerDraft } from './composerDrafts'
import {
  composerInputTestId,
  type ComposerInputSelection,
  type ComposerTextInputProps,
} from './composerInputContract'

type TextArea = Parameters<NonNullable<JSX.IntrinsicElements['textarea']['onChange']>>[0]['currentTarget']

export const ComposerTextInput = memo(function ComposerTextInput({
  ref,
  sessionId,
  conformanceInputState,
  nativeID,
  accessibilityLabel,
  editable,
  autoCapitalize,
  autoCorrect,
  spellCheck,
  hitSlop,
  placeholder,
  placeholderTextColor,
  onFocus,
  onBlur,
  onChangeText,
  onSelectionChange,
  onHeightChange,
  onTouchStart,
  onTouchEnd,
  onTouchCancel,
  style,
}: ComposerTextInputProps) {
  const field = useRef<TextArea>(null)
  const observeSize = useSize((_, height) => onHeightChange(height))
  const attachField = useCallback((element: TextArea | null) => {
    field.current = element
    const disconnect = observeSize(element)
    return () => {
      disconnect?.()
      field.current = null
    }
  }, [observeSize])
  const placeholderColor: Record<'--tm-placeholder', string> = { '--tm-placeholder': placeholderTextColor }
  const pendingRange = useRef<{ text: string; selection: ComposerInputSelection } | null>(null)
  const [testId, setTestId] = useState(() => composerInputTestId(undefined, ''))

  function reportSelection(field: TextArea) {
    const { selectionStart: start, selectionEnd: end } = field
    if (start !== null && end !== null) onSelectionChange({ start, end })
  }

  useImperativeHandle(ref, () => ({
    focus: () => field.current?.focus(),
    replaceDraft(text, selection) {
      pendingRange.current = selection ? { text, selection } : null
    },
  }), [])

  useLayoutEffect(() => {
    const syncDraft = () => {
      const element = field.current
      if (!element) return
      const { draft } = getComposerDraft(sessionId)
      // native typing already changed the field. only write edits from the store.
      if (element.value !== draft) element.value = draft
      const pending = pendingRange.current
      if (pending?.text === draft) {
        pendingRange.current = null
        if (
          element.selectionStart !== pending.selection.start ||
          element.selectionEnd !== pending.selection.end
        ) {
          element.setSelectionRange(pending.selection.start, pending.selection.end)
        }
      }
      if (conformanceInputState) setTestId(composerInputTestId(conformanceInputState, draft))
    }
    const unsubscribe = subscribeComposerDraft(sessionId, syncDraft)
    syncDraft()
    return unsubscribe
  }, [conformanceInputState, sessionId])

  return (
    <textarea
      ref={attachField}
      className="tm-composer-textarea"
      id={nativeID}
      data-testid={conformanceInputState ? testId : composerInputTestId(undefined, '')}
      aria-label={accessibilityLabel}
      placeholder={placeholder}
      disabled={!editable}
      autoComplete="off"
      autoCapitalize={autoCapitalize}
      autoCorrect={autoCorrect ? 'on' : 'off'}
      spellCheck={spellCheck}
      onFocus={onFocus}
      onBlur={onBlur}
      onTouchStart={onTouchStart}
      onTouchEnd={onTouchEnd}
      onTouchCancel={onTouchCancel}
      onChange={({ currentTarget }) => {
        onChangeText(currentTarget.value)
        reportSelection(currentTarget)
      }}
      onSelect={({ currentTarget }) => reportSelection(currentTarget)}
      style={{
        ...style,
        ...placeholderColor,
        ...(hitSlop && {
          '--one-hit-slop-top': `${hitSlop.top}px`,
          '--one-hit-slop-bottom': `${hitSlop.bottom}px`,
        }),
        display: 'block',
        boxSizing: 'border-box',
        fieldSizing: 'content',
        minWidth: 0,
        width: '100%',
        lineHeight: `${style.lineHeight}px`,
        paddingInline: 0,
        margin: 0,
        border: 0,
        backgroundColor: 'transparent',
      }}
    />
  )
})

import type { RefObject } from 'react'

export type ComposerInputSelection = { start: number; end: number }

export type ComposerInputHandle = {
  focus(): void
  replaceDraft(text: string, selection?: ComposerInputSelection): void
}

export type ComposerTextInputProps = {
  ref: RefObject<ComposerInputHandle | null>
  sessionId: string
  conformanceInputState?: 'voice-transcript-review' | 'multiline-cap'
  nativeID: string
  accessibilityLabel: string
  editable: boolean
  autoCapitalize: 'none' | 'sentences' | 'words' | 'characters'
  autoCorrect: boolean
  spellCheck: boolean
  placeholder: string
  placeholderTextColor: string
  hitSlop?: { top: number; bottom: number }
  style: {
    flex: number
    minHeight: number
    maxHeight: number
    color: string
    fontSize: number
    lineHeight: number
    paddingTop: number
    paddingBottom: number
  }
  onChangeText(value: string): void
  onSelectionChange(selection: ComposerInputSelection): void
  onHeightChange(height: number): void
  onFocus(): void
  onBlur(): void
  onTouchStart(): void
  onTouchEnd(): void
  onTouchCancel(): void
}

export function composerInputTestId(
  state: ComposerTextInputProps['conformanceInputState'],
  draft: string,
) {
  if (state === 'voice-transcript-review' && draft.includes('Review the deterministic voice transcript'))
    return 'mobile-composer-voice-transcript-review'
  if (state === 'multiline-cap' && draft.length >= 140)
    return 'mobile-composer-multiline-cap'
  return 'mobile-composer-input'
}

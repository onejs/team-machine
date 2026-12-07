import { style } from 'one'
import * as UI from 'one/ui'
import { Skinned } from 'one/skin'
import type { JSX } from 'one/jsx'
import { useLayoutEffect, useRef, type CSSProperties, type ReactNode } from 'react'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import type { Terminal } from '~/interface/icons/lucide'
import { textInputColors } from '../platform/runtime'
import { RETRO_INPUT_TEXT } from '~/interface/skins/skinTokens'
import { useAppSkinId, useDeviceTiltValues, type AppSkinId } from '~/interface/skins/skinPref'
import { TEXTAREA_MAX_HEIGHT } from './composerModel'
import { getRecentMessages } from './draftLibrary'
import { toolbarLabel, toolbarPill } from './composerToolbar'
import {
  COMPOSER_ACTIONS_ROW_HEIGHT,
  COMPOSER_CLUSTER_INSET,
  COMPOSER_CONTROL_GAP,
  COMPOSER_FONT_SIZE,
  COMPOSER_GLYPH,
  COMPOSER_GLYPH_STROKE,
  COMPOSER_LINE_HEIGHT,
  COMPOSER_TEXT_INSET,
  COMPOSER_TEXT_TOP,
  COMPOSER_TOOLBAR_BOTTOM,
  COMPOSER_TOOLBAR_GAP,
  COMPOSER_TOOLBAR_INSET,
  useShadowScheme,
} from './style'
import type { ComposerButton, ComposerModel } from './useComposer'
import './mobile-composer-chrome.css'

// the text sits COMPOSER_TEXT_INSET in from the card's sides; the control row hangs into
// the side padding by the controls' own inset around their glyphs
export const composerField = style(column, {
  width: '100%', minWidth: 0,
  paddingLeft: COMPOSER_TEXT_INSET, paddingRight: COMPOSER_TEXT_INSET,
  paddingTop: COMPOSER_TEXT_TOP, paddingBottom: COMPOSER_TOOLBAR_GAP,
})
export const composerActions = style(row, {
  width: '100%', minHeight: COMPOSER_ACTIONS_ROW_HEIGHT, alignItems: 'center', userSelect: 'none',
  // a pane too narrow for every control wraps the trailing cluster onto a second line without orphaning controls
  flexWrap: 'wrap', gap: COMPOSER_CONTROL_GAP,
  paddingLeft: COMPOSER_TOOLBAR_INSET, paddingRight: COMPOSER_TOOLBAR_INSET, paddingBottom: COMPOSER_TOOLBAR_BOTTOM,
})
// active chat composers keep one control row even in narrow split panes; leading chips shrink and scroll first
export const composerInlineActions = style(composerActions, { flexWrap: 'nowrap' })
export const composerLeadingActions = style(row, {
  alignItems: 'center', gap: COMPOSER_CONTROL_GAP, minWidth: 0, flexShrink: 1, overflowX: 'auto', scrollbarWidth: 'none',
})
export const composerTrailingActions = style(row, {
  alignItems: 'center', gap: COMPOSER_CONTROL_GAP, marginLeft: 'auto', flexShrink: 0,
})
export const composerSendActions = style(row, { alignItems: 'center', gap: COMPOSER_CONTROL_GAP, marginLeft: 'auto', flexShrink: 0 })

const textarea = style({
  display: 'block',
  boxSizing: 'border-box',
  width: '100%',
  fontFamily: 'inherit',
  fontSize: COMPOSER_FONT_SIZE,
  lineHeight: `${COMPOSER_LINE_HEIGHT}px`,
  padding: 0,
  margin: 0,
  borderWidth: 0,
  backgroundColor: 'transparent',
  outline: 'none',
  fieldSizing: 'content',
  minHeight: COMPOSER_LINE_HEIGHT,
})

export const composerCard = style(column, { position: 'relative' })
export const attachmentStrip = style(column, {
  paddingLeft: COMPOSER_TEXT_INSET, paddingRight: COMPOSER_TEXT_INSET, paddingTop: COMPOSER_CLUSTER_INSET,
})
export const composerSpacer = style(column, fill, { minWidth: 0 })
export const composerError = style(textSize[1], singleLine, { color: 'var(--red10)', fontWeight: '500', maxWidth: 220 })

export function ComposerMetaButton({ icon: Icon, label, onPress }: {
  icon: typeof Terminal
  label: string
  onPress: () => void
}) {
  return (
    <UI.Button
      {...toolbarPill}
      data-testid={`composer-meta-${label.toLowerCase()}`}
      aria-label={label}
      onClick={onPress}
    >
      <Icon size={COMPOSER_GLYPH} strokeWidth={COMPOSER_GLYPH_STROKE} color="color10" />
      <span {...toolbarLabel}>{label}</span>
    </UI.Button>
  )
}

export function ComposerTextArea({ composer, rows, style: size }: {
  composer: ComposerModel
  rows?: number
  style?: CSSProperties
}) {
  const colors = textInputColors(useShadowScheme())
  const retro = useAppSkinId() === 'retro'
  const placeholderColor: Record<'--tm-placeholder', string> = { '--tm-placeholder': retro ? '#596b7d' : colors.placeholder }
  const { draft, inputRef, sessionId } = composer
  const history = useRef<{ sessionId: string; prompts: string[]; index: number } | null>(null)

  useLayoutEffect(() => {
    const current = history.current
    if (!current) return
    if (current.sessionId !== sessionId || current.prompts[current.index] !== draft) {
      history.current = null
      return
    }
    inputRef.current?.setSelectionRange(draft.length, draft.length)
  }, [draft, inputRef, sessionId])

  const onKeyDown: JSX.IntrinsicElements['textarea']['onKeyDown'] = (event) => {
    const { key, currentTarget: input, altKey, ctrlKey, metaKey, shiftKey } = event
    if ((key !== 'ArrowUp' && key !== 'ArrowDown') || composer.commands.matches.length) {
      composer.onDraftKeyDown?.(event)
      return
    }
    if (altKey || ctrlKey || metaKey || shiftKey || event.nativeEvent.isComposing) return
    const { value, selectionStart, selectionEnd } = input
    const current = history.current
    // an untouched recalled prompt walks history from its first or last line;
    // anywhere else the arrows move the caret.
    const atBoundary = selectionStart !== null && selectionStart === selectionEnd && (key === 'ArrowUp'
      ? !value.slice(0, selectionStart).includes('\n')
      : !value.slice(selectionStart).includes('\n'))
    if (current?.sessionId === sessionId && current.prompts[current.index] === value) {
      if (!atBoundary) return
      const index = current.index + (key === 'ArrowUp' ? 1 : -1)
      event.preventDefault()
      if (index >= current.prompts.length) return
      history.current = index < 0 ? null : { ...current, index }
      composer.updateDraft(current.prompts[index] ?? '')
    } else if (key === 'ArrowUp' && !value) {
      const prompts = getRecentMessages().map((message) => message.body)
      if (!prompts.length) return
      event.preventDefault()
      history.current = { sessionId, prompts, index: 0 }
      composer.updateDraft(prompts[0]!)
    }
  }

  const field = (
    <textarea
      ref={composer.inputRef}
      {...textarea}
      className={`${textarea.className} tm-composer-textarea`}
      data-testid="composer-input"
      value={composer.draft}
      onChange={(event) => {
        history.current = null
        composer.updateDraft(event.currentTarget.value)
      }}
      onKeyDown={onKeyDown}
      enterKeyHint="send"
      rows={rows}
      placeholder={composer.placeholder}
      style={{
        ...placeholderColor,
        ...size,
        maxHeight: TEXTAREA_MAX_HEIGHT,
        color: retro ? RETRO_INPUT_TEXT : composer.inert && !composer.draft ? colors.placeholder : colors.text,
        opacity: composer.inert ? 0.6 : 1,
        overflowY: 'auto',
      }}
    />
  )
  return retro ? <Skinned skin="composer.input" render={field} /> : field
}

// shared hardware-skin shader state for web and Mac composers
export function useComposerSkinState() {
  const scheme = useShadowScheme()
  const skinId = useAppSkinId()
  const skinned = skinId !== 'system'
  const tilt = useDeviceTiltValues(skinId === 'hardware')
  const shaderState = {
    dark: scheme === 'dark' ? 1 : 0,
    dpr: globalThis.devicePixelRatio || 2,
    tiltX: tilt.tiltX,
    tiltY: tilt.tiltY,
  }
  return { scheme, skinId, skinned, shaderState }
}

// the send key a hardware skin draws; each platform passes its own glyph
export function SkinnedComposerSend({ action, skinId, height, children }: {
  action: ComposerButton
  skinId: AppSkinId
  height: number
  children: ReactNode
}) {
  const { shaderState } = useComposerSkinState()
  const retro = skinId === 'retro'
  return (
    <Skinned
      as="button"
      skin="composer.send"
      state={{
        ready: retro ? action.available : action.available ? 1 : 0,
        press: 0,
        ...shaderState,
      }}
      data-testid={action.stop ? 'composer-stop' : 'composer-send'}
      aria-label={action.label}
      aria-disabled={!action.enabled}
      onClick={action.enabled ? action.press : undefined}
      style={{
        width: retro && !action.stop ? 58 : 40,
        height,
        borderRadius: skinId === 'chrome' ? 10 : 6,
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        border: retro ? undefined : 0,
        backgroundColor: retro ? undefined : 'transparent',
        fontSize: retro ? 13 : undefined,
        fontWeight: retro ? '700' : undefined,
      }}
    >
      {children}
    </Skinned>
  )
}

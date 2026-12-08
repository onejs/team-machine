import { style } from 'one'
import * as UI from 'one/ui'
import { Skinned } from 'one/skin'
import { createContext, useContext, useEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { ArrowUp, Mic, Terminal } from '~/interface/icons/lucide'
import { column } from '~/interface/layout'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { listenToComposerFiles } from './composerFiles'
import { renderMenuActions } from './menuActions'
import { useTerminalToggle } from '~/features/session/mainSurfacePref'
import { composerCard, SkinnedComposerSend, useComposerSkinState } from './composerParts'
import { toolbarButton, toolbarButtonOn } from './composerToolbar'
import {
  COMPOSER_CONTROL,
  COMPOSER_GLYPH,
  COMPOSER_GLYPH_STROKE,
  COMPOSER_RADIUS,
  composerPillShadow,
  composerSurface,
} from './style'
import type { ComposerButton, ComposerModel } from './useComposer'

const pane = style(column, {
  // the feed's rows inset by this same token, so the box edges meet the text column
  paddingInline: 'var(--c-space-4)',
  paddingBlock: 'var(--c-space-2)',
})
// send and stop are the one filled control: a disc the size of the others' highlight
const sendButton = style(column, {
  width: COMPOSER_CONTROL, height: COMPOSER_CONTROL, borderRadius: COMPOSER_CONTROL / 2, alignItems: 'center', justifyContent: 'center',
  userSelect: 'none', backgroundColor: { default: 'var(--color5)', hover: 'var(--color5)' },
})
const enabledSendButton = style(sendButton, { backgroundColor: { default: 'var(--color11)', hover: 'var(--color10)' } })
const stopGlyph = style(column, { width: 10, height: 10, borderRadius: 2, backgroundColor: 'var(--color1)' })

type FileHandler = (files: File[]) => void
const ComposerFilesContext = createContext<RefObject<FileHandler | null> | null>(null)

// the card outlives a chat switch; the contents inside it remount per chat and
// hand the card their file handler, so a paste or drop lands in the chat on screen
export function ComposerSurface({ children }: { children: ReactNode }) {
  const { scheme, skinId, skinned, shaderState } = useComposerSkinState()
  const card = useRef<HTMLDivElement>(null)
  const onFiles = useRef<FileHandler | null>(null)
  const [dropping, setDropping] = useState(false)
  useEffect(() => {
    const element = card.current
    if (element) return listenToComposerFiles(element, (files) => onFiles.current?.(files), setDropping)
  }, [])
  return (
    <div {...pane} data-testid="composer-pane">
      <Skinned
        skin="composer.glass"
        state={skinned ? shaderState : undefined}
        {...composerCard}
        ref={card}
        data-testid="composer-card"
        style={
          skinId === 'chrome'
            ? {
                position: 'relative',
                borderRadius: COMPOSER_RADIUS,
                backgroundColor: 'transparent',
                borderWidth: 0,
                boxShadow: 'none',
                overflow: 'visible',
                padding: 6,
              }
            : skinned
              ? {
                  position: 'relative',
                  padding: 3,
                }
              : {
                  borderRadius: COMPOSER_RADIUS,
                  backgroundColor: composerSurface(scheme),
                  backdropFilter: 'blur(20px) saturate(1.8)',
                  boxShadow: dropping ? `0 0 0 1px var(--accent8), ${composerPillShadow(scheme)}` : composerPillShadow(scheme),
                  overflow: 'hidden',
                }
        }
      >
        <ComposerFilesContext.Provider value={onFiles}>{children}</ComposerFilesContext.Provider>
      </Skinned>
    </div>
  )
}

export function useComposerFiles(addFiles: FileHandler) {
  const target = useContext(ComposerFilesContext)
  useEffect(() => {
    if (!target) return
    target.current = addFiles
    return () => {
      if (target.current === addFiles) target.current = null
    }
  }, [addFiles, target])
}

export function ComposerTerminalButton({ session }: { session: SessionRow }) {
  const terminal = useTerminalToggle(session)
  if (!terminal) return null
  const { shown } = terminal
  return (
    <div
      {...(shown ? toolbarButtonOn : toolbarButton)}
      role="button"
      tabIndex={0}
      aria-label={shown ? 'Show chat' : 'Show terminal'}
      aria-pressed={shown}
      data-testid="chat-terminal-toggle"
      onClick={terminal.toggle}
      onKeyDown={(event) => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault()
          terminal.toggle()
        }
      }}
    >
      <Terminal size={COMPOSER_GLYPH} strokeWidth={COMPOSER_GLYPH_STROKE} color={shown ? 'color12' : 'color10'} />
    </div>
  )
}

export function ComposerVoiceButton({ voice }: { voice: ComposerModel['voice'] }) {
  return (
    <div
      {...toolbarButton}
      style={{ opacity: voice.disabled || voice.transcribing ? 0.45 : 1 }}
      role="button"
      tabIndex={voice.disabled ? -1 : 0}
      aria-disabled={voice.disabled || undefined}
      aria-label={voice.label}
      onPointerDown={voice.pointerDown}
      onPointerUp={voice.pointerUp}
      onPointerCancel={voice.pointerUp}
      onKeyDown={(event) => {
        if (voice.disabled || event.repeat) return
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault()
          voice.pointerDown()
        }
      }}
      onKeyUp={(event) => {
        if (event.key === 'Enter' || event.key === ' ') voice.pointerUp()
      }}
    >
      <Mic
        size={COMPOSER_GLYPH}
        strokeWidth={COMPOSER_GLYPH_STROKE}
        color={voice.transcribing ? 'accent10' : voice.recording ? 'red10' : voice.disabled ? 'color8' : 'color10'}
      />
    </div>
  )
}

export function ComposerSendButton({ action }: { action: ComposerButton }) {
  if (!action.deliveries) return <ComposerSendGlyphButton action={action} />
  return (
    <UI.ContextMenu.Root>
      <UI.ContextMenu.Trigger>
        <ComposerSendGlyphButton action={action} />
      </UI.ContextMenu.Trigger>
      <UI.ContextMenu.Popup className="tm-menu">{renderMenuActions(action.deliveries)}</UI.ContextMenu.Popup>
    </UI.ContextMenu.Root>
  )
}

function ComposerSendGlyphButton({ action }: { action: ComposerButton }) {
  const skinId = useAppSkinId()
  if (skinId !== 'system') {
    return (
      <SkinnedComposerSend action={action} skinId={skinId} height={30}>
        {action.stop ? (
          <div {...stopGlyph} />
        ) : skinId === 'retro' ? (
          <span>Reply</span>
        ) : (
          <ArrowUp size={16} color={skinId === 'chrome' && action.available ? '#0d1a06' : action.available ? 'white' : 'color9'} />
        )}
      </SkinnedComposerSend>
    )
  }
  return (
    <UI.Button
      {...(action.available ? enabledSendButton : sendButton)}
      data-testid={action.stop ? 'composer-stop' : 'composer-send'}
      aria-label={action.label}
      aria-disabled={!action.enabled}
      onClick={action.enabled ? action.press : undefined}
    >
      {action.stop ? (
        <div {...stopGlyph} />
      ) : (
        <ArrowUp size={COMPOSER_GLYPH} color={action.available ? 'color1' : 'color9'} />
      )}
    </UI.Button>
  )
}

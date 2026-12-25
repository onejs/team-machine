import { One, style, type SFSymbolName } from 'one'
import { Gestures, useGesture } from 'one/gestures'
import { iOS } from 'one/ios'
import { column, fill, row, singleLine } from '~/interface/layout'
import { Glass } from '~/ui/Glass'
import { useAppTheme } from '~/interface/platform/useAppTheme'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { TE_FONT_MECH, TE_SIGNAL } from '~/interface/skins/teHardwareSkin'
import { GlassIconButton } from './GlassIconButton'
import { memo, useCallback, useRef, type ReactNode } from 'react'
import { useStableCallback } from './useStableCallback'
import {
  Archive,
  ChevronLeft,
  ChevronRight,
  Copy,
  Download,
  Ellipsis,
  MessageSquare,
  Mic,
  RefreshCw,
  Bookmark,
  SquareArrowOutUpRight,
  ThumbsUp,
  X,
} from '~/interface/icons/lucide'
import { openMobileChat } from './mobile/openMobileChat'
import { MinusIcon } from '~/interface/icons/phosphor/MinusIcon'
import { PIP_BAND_ROW_HEIGHT } from './floatingCardGeometry'
import { DECK_ACTION_CELL_H, DECK_ACTION_COMPACT_H, DECK_COMPOSER_CARD_INSET, type PipDeckActions } from './floatingPipStack'
import { usePipReplyOccupiedHeight } from './SharedMobileComposer'
import { PipActionRows, PipTitleFrame, PipTitleText } from './PipPresentation.native'

// mobile PiP controls: the expanded deck's action row, the docked card's compact
// band and the title chip.
export { PIP_BAND_ROW_HEIGHT }
// the room a card's scrolling content keeps at its bottom, so its last lines
// scroll clear of the reply composer inside the card at its current height.
export function usePipContentBottomInset() {
  const composer = usePipReplyOccupiedHeight()
  return (composer ? composer + DECK_COMPOSER_CARD_INSET : 0) + PIP_CONTENT_END_GAP
}
const PIP_CONTENT_END_GAP = 16
// the docked card reserves a fixed touch area for its controls.
export const PIP_COMPACT_BAND_HEIGHT = 36

// Every band in this app is drawn over a dark gradient blur: the maximized row
// sits on the deck's black backdrop, the compact one on the mini card's own
// blurred corner. So the icons are white, not a theme token. `color12` followed
// the app/card theme and went near-black on a light one, which is a control that
// has disappeared into its own background. A surface that genuinely needs
// another color passes one (the terminal band does).
const BAND_ICON_COLOR = '#fff'

const BUTTON_TARGET = 44
const ICON_SIZE = 22
const WINDOW_BUTTON_SIZE = 38
const WINDOW_BUTTON_CARD_INSET = 6
const COMPACT_BUTTON_TARGET = 32
const COMPACT_ICON_SIZE = 15

// an expanded-band control is a flex slot that grows to fill its share of the
// row with the icon centered in it; the minimum width keeps the 44pt target
// when the row is crowded, and flexBasis 0 keeps a slot's own content from
// inflating its share so every kind's row reads the same. the compact band
// stays fixed: the 132pt docked card has no room to distribute, and a flexed
// slot would float its X into the middle of the thumbnail instead of the
// blurred corner.
const bandButtonDisabled = style(column, {
  position: 'relative',
  flexGrow: 1,
  flexBasis: 0,
  minWidth: BUTTON_TARGET,
  height: BUTTON_TARGET,
  alignItems: 'center',
  justifyContent: 'center',
  opacity: 0.4,
  userSelect: 'none',
  '--one-hit-slop': 4,
})

const bandButton = style(bandButtonDisabled, {
  opacity: { default: 1, active: 0.55 },
  transform: { default: 'scale(1)', active: 'scale(0.92)' },
})

const compactBandButtonDisabled = style(bandButtonDisabled, {
  flexGrow: 0,
  flexBasis: 'auto',
  minWidth: COMPACT_BUTTON_TARGET,
  height: COMPACT_BUTTON_TARGET,
  '--one-hit-slop': 6,
})

const compactBandButton = style(compactBandButtonDisabled, {
  opacity: { default: 1, active: 0.55 },
  transform: { default: 'scale(1)', active: 'scale(0.92)' },
})

const actionCellDisabled = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  gap: 3,
  opacity: 0.35,
  userSelect: 'none',
})

const actionCell = style(actionCellDisabled, { opacity: { default: 1, active: 0.45 } })
// the bottom row's touch area runs on to the screen's edge, where a thumb lands
const BOTTOM_ROW_REACH = { marginBottom: -8, paddingBottom: 8 } as const
const actionCellIcon = style(column, {
  width: 20,
  height: 20,
  alignItems: 'center',
  justifyContent: 'center',
})
const browserMenu = style(column, fill, { userSelect: 'none' })

const actionCellLabel = style(singleLine, {
  fontFamily: 'var(--f-family)',
  fontSize: 11,
  lineHeight: '12px',
  fontWeight: '500',
  color: 'var(--color12)',
  userSelect: 'none',
})

// the band layers pass touches through their empty space; only the buttons in
// them take hits, and only while the band is live.
const sessionBand = style(column, {
  position: 'absolute',
  left: 0,
  right: 0,
  bottom: 0,
  height: PIP_BAND_ROW_HEIGHT,
  justifyContent: 'flex-end',
  pointerEvents: 'none',
})

const windowControls = style(row, {
  position: 'absolute',
  right: 10,
  alignItems: 'center',
  gap: 6,
})

const sessionBandRow = style(row, {
  height: PIP_BAND_ROW_HEIGHT,
  paddingInline: 10,
  alignItems: 'center',
  gap: 2,
})

const compactBand = style(column, {
  height: PIP_COMPACT_BAND_HEIGHT,
  justifyContent: 'flex-end',
  pointerEvents: 'none',
})

const compactBandRow = style(row, {
  flexGrow: 1,
  paddingInline: 6,
  paddingBottom: 5,
  alignItems: 'flex-end',
})

export function PipBandButton({
  onPress,
  label,
  compact = false,
  disabled = false,
  live = true,
  children,
}: {
  onPress?: () => void
  label: string
  compact?: boolean
  disabled?: boolean
  live?: boolean
  children: ReactNode
}) {
  return (
    <div
      {...(compact ? (disabled ? compactBandButtonDisabled : compactBandButton) : disabled ? bandButtonDisabled : bandButton)}
      style={{ pointerEvents: live ? 'auto' : 'none' }}
      onClick={disabled ? undefined : onPress}
      role="button"
      aria-label={label}
      aria-disabled={disabled}
    >
      {children}
    </div>
  )
}

export type PipBandTitle = { title: string; subtitle: string }

// portrait uses two rows of labeled actions. landscape uses one row of icons.
export const PipControlBand = memo(function PipControlBand({
  bar = false,
  compact: compactRow = false,
  onArchive,
  archiveLabel,
  onMinimize,
  minimizeLabel = 'Minimize',
  onRestoreLast,
  onCopy,
  onOpen,
  openLabel,
  onDownload,
  onSave,
  saved = false,
  onOpenChat,
  onClearAll,
  browser,
}: {
  // only the content's own actions, as icons for the card's bar.
  bar?: boolean
  // one row of icons, for a landscape screen.
  compact?: boolean
  onArchive?: () => void
  archiveLabel?: string
  // press and hold Clear to clear every card in the deck.
  onClearAll?: () => void
  onMinimize?: () => void
  minimizeLabel?: string
  // press and hold Minimize to bring back the most recently closed card.
  onRestoreLast?: () => void
  onCopy?: () => void
  // open the content outside the deck: a site in the browser, a file in Quick Look.
  onOpen?: () => void
  openLabel?: string
  onDownload?: () => void
  // save for later: the card goes to Saved and leaves the deck.
  onSave?: () => void
  saved?: boolean
  // the chat that shared this card.
  onOpenChat?: () => void
  browser?: PipDeckActions['browser']
}) {
  const compact = compactRow || bar
  const palette = useAppTheme()
  const hardware = useAppSkinId() === 'hardware'
  const ink = palette.color12
  const clearInk = hardware ? TE_SIGNAL : palette.red10
  const browserActions = [
    { id: 'copy', title: 'Copy Link', select: onCopy },
    { id: 'open', title: openLabel ?? 'Open in browser', select: onOpen },
    { id: 'save', title: saved ? 'Remove from saved' : 'Save for later', select: onSave },
    { id: 'share', title: 'Share Link', select: onDownload },
  ]
  const content = browser ? [
    <ActionCell key="back" compact={compact} label="Back" disabled={!browser.canGoBack} onPress={browser.onBack}>
      <ChevronLeft size={CELL_ICON} color={ink as never} />
    </ActionCell>,
    <ActionCell key="forward" compact={compact} label="Forward" disabled={!browser.canGoForward} onPress={browser.onForward}>
      <ChevronRight size={CELL_ICON} color={ink as never} />
    </ActionCell>,
    <ActionCell key="reload" compact={compact} label="Reload" onPress={browser.onReload}>
      <RefreshCw size={CELL_ICON} color={ink as never} />
    </ActionCell>,
    <div {...browserMenu} key="more">
      <iOS.Menu
        style={{ width: '100%', height: bar ? 34 : compact ? DECK_ACTION_COMPACT_H : DECK_ACTION_CELL_H }}
        accessibilityLabel="More browser actions"
        items={browserActions.filter(({ select }) => select).map(({ id, title }) => ({ type: 'action', id, title }))}
        onAction={(id) => browserActions.find((action) => action.id === id)?.select?.()}
      >
        <div {...actionCellDisabled} style={{ opacity: 1 }}>
          <div {...actionCellIcon}>
            <Ellipsis size={CELL_ICON} color={ink as never} />
          </div>
          {compact ? null : <span {...actionCellLabel}>More</span>}
        </div>
      </iOS.Menu>
    </div>,
  ] : [
    <ActionCell key="copy" compact={compact} label="Copy" disabled={!onCopy} onPress={onCopy}>
      <Copy size={CELL_ICON} color={ink as never} />
    </ActionCell>,
    <ActionCell key="open" compact={compact} label="Open" disabled={!onOpen} onPress={onOpen} accessibilityLabel={openLabel}>
      <SquareArrowOutUpRight size={CELL_ICON} color={ink as never} />
    </ActionCell>,
    <ActionCell
      key="save"
      compact={compact}
      label={saved ? 'Saved' : 'Save'}
      disabled={!onSave}
      onPress={onSave}
      accessibilityLabel={saved ? 'Remove from saved' : 'Save for later'}
    >
      <Bookmark size={CELL_ICON} color={ink} filled={saved} />
    </ActionCell>,
    <ActionCell key="download" compact={compact} label="Download" disabled={!onDownload} onPress={onDownload}>
      <Download size={CELL_ICON} color={ink as never} />
    </ActionCell>,
  ]
  const window = [
    <ActionCell
      key="hide"
      bottomRow
      compact={compact}
      label={minimizeLabel}
      disabled={!onMinimize}
      onPress={onMinimize}
      onLongPress={onRestoreLast}
      accessibilityHint={onRestoreLast ? 'Hold to restore last closed card' : undefined}
    >
      <MinusIcon size={CELL_ICON} color={ink as never} />
    </ActionCell>,
    <ActionCell
      key="chat"
      bottomRow
      compact={compact}
      label="Chat"
      disabled={!onOpenChat}
      onPress={onOpenChat}
      accessibilityLabel="Open the chat that shared this"
    >
      <MessageSquare size={CELL_ICON_BOXED} color={ink as never} />
    </ActionCell>,
    <ActionCell
      key="clear"
      bottomRow
      compact={compact}
      label="Clear"
      color={clearInk}
      disabled={!onArchive}
      onPress={onArchive}
      onLongPress={onClearAll}
      accessibilityLabel={archiveLabel}
      accessibilityHint={onClearAll ? 'Hold to clear every card' : undefined}
      oneId="pip-band-clear"
    >
      <X size={CELL_ICON_BOXED} color={clearInk as never} strokeWidth={2.2} />
    </ActionCell>,
  ]
  if (bar) return <>{content.map((cell) => <div {...barSlot} key={cell.key}>{cell}</div>)}</>
  return <PipActionRows compact={compact} primary={compact ? content : []} secondary={window} />
})
export const barSlot = style(column, fill, { position: 'relative', height: 34 })

// a card's bar where there is no reply to write: its content actions alone
export function PipContentBar({ children }: { children: ReactNode }) {
  return (
    <div {...contentBar}>
      <Glass radius={24} style={{ position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 }} />
      <div {...contentBarRow}>{children}</div>
    </div>
  )
}
const contentBar = style({ position: 'absolute', left: DECK_COMPOSER_CARD_INSET, right: DECK_COMPOSER_CARD_INSET, bottom: DECK_COMPOSER_CARD_INSET, height: 48 })
const contentBarRow = style(row, { position: 'absolute', left: 8, right: 8, top: 7, height: 34, alignItems: 'center' })
export function PipBarIcon({ label, onPress, children }: { label: string; onPress?: () => void; children: ReactNode }) {
  return <div {...barSlot}><ActionCell compact label={label} onPress={onPress}>{children}</ActionCell></div>
}

const CELL_ICON = 18
// solid-outline square and X glyphs read visually heavier than open strokes at the same pixel box.
const CELL_ICON_BOXED = 15.5

const ActionCell = memo(function ActionCell({
  bottomRow = false,
  compact,
  label,
  color,
  disabled = false,
  onPress,
  onLongPress,
  accessibilityLabel,
  accessibilityHint,
  oneId,
  children,
}: {
  bottomRow?: boolean
  compact: boolean
  label: string
  color?: string
  disabled?: boolean
  onPress?: () => void
  onLongPress?: () => void
  accessibilityLabel?: string
  accessibilityHint?: string
  oneId?: string
  children: ReactNode
}) {
  const longPressedAt = useRef(0)
  const handleLongPressStart = useStableCallback(() => {
    longPressedAt.current = Date.now()
    onLongPress?.()
  })
  const longPress = useGesture(
    Gestures.longPress({
      enabled: !disabled && !!onLongPress,
      onStart: handleLongPressStart,
    })
  )
  const hardware = useAppSkinId() === 'hardware'
  const handleClick = () => {
    if (Date.now() - longPressedAt.current < 350) return
    onPress?.()
  }
  return (
    <div
      ref={longPress}
      {...(disabled ? actionCellDisabled : actionCell)}
      style={bottomRow ? BOTTOM_ROW_REACH : undefined}
      data-one-id={oneId}
      onClick={disabled ? undefined : handleClick}
      role="button"
      aria-label={accessibilityLabel ?? label}
      aria-description={accessibilityHint}
      aria-disabled={disabled}
    >
      <div {...actionCellIcon}>{children}</div>
      {compact ? null : (
        <span
          {...actionCellLabel}
          style={{
            ...(color ? { color } : undefined),
            ...(hardware ? { fontFamily: TE_FONT_MECH, letterSpacing: 0.25 } : undefined),
          }}
        >
          {label}
        </span>
      )}
    </div>
  )
})

// the session terminal/chat float's band: drawn INSIDE the strip the pane
// reserves under the terminal (FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE), with
// window controls floating over the content's lower edge. the share deck uses
// PipControlBand's one row under the card instead.
export const PipSessionBand = memo(function PipSessionBand({
  onClose,
  closeLabel,
  onArchive,
  archiveLabel,
  onMinimize,
  minimizeLabel = 'Minimize',
  onDownload,
  onPrevious,
  onNext,
  windowControlGap = 0,
  chatSessionId,
  onApprove,
  iconColor = BAND_ICON_COLOR,
  onStartVoice,
  live = true,
}: {
  onClose: () => void
  closeLabel: string
  onArchive?: () => void
  archiveLabel?: string
  onMinimize?: () => void
  minimizeLabel?: string
  onDownload?: () => void
  onPrevious?: () => void
  onNext?: () => void
  // the shared deck's action row sits below a gap; the window buttons climb
  // across that gap so their glass rests fully inside the card.
  windowControlGap?: number
  // the session that shared this content, when the card came from a share. This
  // is a session id and not a free-form action slot on purpose: a way back to
  // the chat that sent you something belongs on EVERY shared surface, and a slot
  // is how one kind ends up with it and the next kind quietly does not.
  chatSessionId?: string
  onApprove?: () => void
  iconColor?: string
  // the mic is only drawn when the card has somewhere to send speech (a session).
  // the transcript itself is never drawn in the band: PipVoiceRow renders it
  // below the card, in the outer area, where the owner places it.
  onStartVoice?: () => void
  // false while the pane is minimized: the band stays drawn but takes no touches.
  live?: boolean
}) {
  // the card can be light or dark independently of the lower scrim. system
  // glass already adapts to the app appearance, so its glyphs use the matching
  // semantic foreground instead of inheriting the action row's white ink.
  const windowIconColor = useAppTheme().color12
  const openOwningChat = useCallback(() => {
    if (!chatSessionId) return
    // minimize first: the chat is a full-screen route, and leaving an expanded
    // card covering it means arriving at the conversation you asked for behind
    // the thing you were reading.
    onMinimize?.()
    void openMobileChat(chatSessionId)
  }, [chatSessionId, onMinimize])
  const hits = live ? 'auto' : 'none'
  const windowButtons = [
    onPrevious
      ? {
          key: 'previous',
          label: 'Previous floating card',
          symbol: 'chevron.left' as SFSymbolName,
          onPress: onPrevious,
          icon: <ChevronLeft size={19} color={windowIconColor} />,
        }
      : null,
    onNext
      ? {
          key: 'next',
          label: 'Next floating card',
          symbol: 'chevron.right' as SFSymbolName,
          onPress: onNext,
          icon: <ChevronRight size={19} color={windowIconColor} />,
        }
      : null,
    onMinimize
      ? {
          key: 'minimize',
          label: minimizeLabel,
          symbol: 'minus' as SFSymbolName,
          onPress: onMinimize,
          icon: <MinusIcon size={19} color={windowIconColor} />,
        }
      : null,
    {
      key: 'close',
      label: closeLabel,
      symbol: 'xmark' as SFSymbolName,
      onPress: onClose,
      icon: <X size={19} color={windowIconColor} />,
    },
  ].filter((button): button is NonNullable<typeof button> => button !== null)

  return (
    <div {...sessionBand}>
      <div {...windowControls} style={{ top: -(WINDOW_BUTTON_SIZE + WINDOW_BUTTON_CARD_INSET + windowControlGap), pointerEvents: hits }}>
        {One.platform === 'ios' ? (
          <iOS.GlassEffectContainer spacing={6}>
            <iOS.HStack spacing={6}>
              {windowButtons.map((button) => (
                <iOS.Button
                  key={button.key}
                  accessibilityLabel={button.label}
                  onPress={button.onPress}
                  swiftStyle={{ buttonStyle: 'plain' }}
                >
                  <iOS.GlassEffect
                    glass="regular"
                    interactive
                    shape="circle"
                    swiftStyle={{
                      frameWithWidthAndHeightAndAlignment: {
                        width: WINDOW_BUTTON_SIZE,
                        height: WINDOW_BUTTON_SIZE,
                        alignment: 'center',
                      },
                    }}
                  >
                    <iOS.Image
                      systemName={button.symbol}
                      swiftStyle={{ fontSize: 16, fontWeight: 'medium', foregroundStyle: windowIconColor }}
                    />
                  </iOS.GlassEffect>
                </iOS.Button>
              ))}
            </iOS.HStack>
          </iOS.GlassEffectContainer>
        ) : (
          windowButtons.map((button) => (
            <GlassIconButton key={button.key} label={button.label} size={WINDOW_BUTTON_SIZE} onPress={button.onPress}>
              {button.icon}
            </GlassIconButton>
          ))
        )}
      </div>
      <div {...sessionBandRow}>
        {onArchive ? (
          <PipBandButton onPress={onArchive} label={archiveLabel ?? 'Archive floating card'} live={live}>
            <Archive size={ICON_SIZE} color={iconColor} />
          </PipBandButton>
        ) : null}
        {chatSessionId ? (
          <PipBandButton onPress={openOwningChat} label="Open the chat that shared this" live={live}>
            <MessageSquare size={ICON_SIZE} color={iconColor} />
          </PipBandButton>
        ) : null}
        {onApprove ? (
          <PipBandButton onPress={onApprove} label="Approve shared item" live={live}>
            <ThumbsUp size={ICON_SIZE} color={iconColor} />
          </PipBandButton>
        ) : null}
        {onStartVoice ? (
          <PipBandButton onPress={onStartVoice} label="Dictate a message" live={live}>
            <Mic size={ICON_SIZE} color={iconColor} />
          </PipBandButton>
        ) : null}
        {onDownload ? (
          <PipBandButton onPress={onDownload} label="Download or share this item" live={live}>
            <Download size={ICON_SIZE} color={iconColor} />
          </PipBandButton>
        ) : null}
      </div>
    </div>
  )
})
// Liquid glass chip positioned above the PiP, outside the frame.
// Used by both docked and expanded cards.
export const PipTitleChip = memo(function PipTitleChip({
  title,
  agent,
  compact = false,
  tint = 'default',
}: {
  title?: string | PipBandTitle
  // the agent that shared the card, on its own line under the title (expanded).
  agent?: string
  compact?: boolean
  tint?: 'light' | 'dark' | 'default'
}) {
  const text = typeof title === 'string' ? title : title?.title
  if (!text) return null
  const agentLine = compact ? undefined : agent
  const maxWidth = compact ? 112 : 300
  const paddingHorizontal = compact ? 8 : agentLine ? 14 : 12
  const textWidth = maxWidth - 2 * paddingHorizontal

  // compact: a small chip ON the docked card, just under its top edge.
  // expanded: a bigger chip floating ABOVE the maximized card, centered. The
  // capsule is real glass, not a dark wash: the material is what reads as a
  // chip over busy content.
  return (
    <PipTitleFrame compact={compact} hasAgent={!!agentLine}>
      <Glass
        radius={999}
        style={{
          maxWidth,
          height: compact ? 20 : agentLine ? 38 : 24,
          paddingInline: paddingHorizontal,
          justifyContent: 'center',
          alignItems: 'center',
        }}
      >
        <PipTitleText compact={compact} maxWidth={textWidth}>{text}</PipTitleText>
        {agentLine ? <PipTitleText secondary maxWidth={textWidth}>{agentLine}</PipTitleText> : null}
      </Glass>
    </PipTitleFrame>
  )
})

// compact controls are two floating glass buttons, not a blur bar: deck
// navigation bottom-left, close bottom-right. glass is the material, so each
// control reads over busy thumbnails without a haze strip behind it.
export const PipCompactBand = memo(function PipCompactBand({
  onClose,
  onCloseAll,
  closeLabel,
  onPrevious,
  previousLabel = 'Previous floating card',
  iconColor: iconColorProp,
  live = true,
}: {
  onClose: () => void
  // press and hold close to close every card in the deck.
  onCloseAll?: () => void
  closeLabel: string
  // retained for the callers' archive plumbing; the band draws no button.
  onArchive?: () => void
  archiveLabel?: string
  onPrevious?: () => void
  previousLabel?: string
  iconColor?: string
  // false while the card is expanded: the band stays mounted but takes no touches.
  live?: boolean
}) {
  // the docked card's buttons sit over whatever the card shows, usually a light
  // page in light mode. white glyphs vanished there whenever the glass rendered
  // flat; the theme's own ink matches the glass, which follows the appearance.
  const palette = useAppTheme()
  const iconColor = iconColorProp ?? palette.color12
  const hasPrevious = typeof onPrevious === 'function'

  const hits = live ? 'auto' : 'none'
  return (
    <div {...compactBand}>
      <div {...compactBandRow} style={{ justifyContent: hasPrevious ? 'space-between' : 'flex-end' }}>
        {hasPrevious ? (
          <div style={{ pointerEvents: hits }}>
            <GlassIconButton label={previousLabel} size={30} onPress={onPrevious}>
              <ChevronLeft size={COMPACT_ICON_SIZE} color={iconColor} />
            </GlassIconButton>
          </div>
        ) : null}
        <div style={{ pointerEvents: hits }}>
          <GlassIconButton
            label={closeLabel}
            hint={onCloseAll ? 'Hold to close every card' : undefined}
            size={30}
            onPress={onClose}
            onLongPress={onCloseAll}
          >
            <X size={COMPACT_ICON_SIZE} color={iconColor} />
          </GlassIconButton>
        </div>
      </div>
    </div>
  )
})

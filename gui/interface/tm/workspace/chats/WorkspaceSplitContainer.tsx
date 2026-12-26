import { style, useCommand, useIsFocused } from 'one'
import * as UI from 'one/ui'
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { PaneConversationProvider, useTeamMachineRosterSession, useTeamMachineSessionsReader } from '~/features/tm/store'
import { ChevronDown, FileDiff, MessageSquare, Plus, Terminal, X } from '~/interface/icons/lucide'
import { column, fill, row, singleLine, smallButton, textSize } from '~/interface/layout'
import { useToastPane } from '~/interface/platform/toastPlacement'
import { useSize } from '~/interface/useSize'
import { menuPopup } from '../../menuActions'
import type { OverviewCard } from '../../overviewModel'
import { useShellOverviewCards } from '../../useShellOverviewCards'
import { useWorkspaceWindow } from '../../useWorkspaceWindow'
import { HEADER_BACKGROUND } from '../appearance'
import { useWorkspaceInsets, WorkspaceInsets } from '../insets'
import { useWorkspaceShellState } from '../WorkspaceRoutes'
import {
  isSafeWebviewUrl,
  registerCustomPane,
  removeCustomPane,
  useCustomPanes,
  type CustomPaneKind,
} from '../paneRegistry'
import {
  ChatBoardOpener,
  clampBottomTerminalHeight,
  clampSplitRatio,
  closeSideSplit,
  DEFAULT_BOTTOM_TERMINAL_HEIGHT,
  DEFAULT_SPLIT_RATIO,
  openInSideSplit,
  registerSplitPaneFocus,
  setActiveSplitPane,
  setBottomTerminalHeight,
  setBottomTerminalOpen,
  setSplitRatio,
  toggleActiveSplitPane,
  toggleBoardInSideSplit,
  toggleBottomTerminal,
  toggleSideSplit,
  useBottomTerminalHeight,
  useBottomTerminalOpen,
  useSecondaryPane,
  useSplitRatio,
  type SecondaryPane,
} from '../splitState'
import { CHAT_BOARD_TITLES, ChatBoardPane } from './ChatBoardPane'
import { ChatPane } from './ChatPane'
import { CustomPaneView } from './CustomPaneView'
import { SessionDiffPane } from './SessionDiffPane'
import { ShareSplitPane } from './ShareSplitPane'
import { WorkspaceChat } from './state'
import { TerminalPane } from './TerminalPane'

const outerColumn = style(column, fill, { minHeight: 0, minWidth: 0, position: 'relative' })
const splitRow = style(row, fill, { minHeight: 0, minWidth: 0, position: 'relative', overflow: 'hidden' })
const paneColumn = style(column, { minHeight: 0, minWidth: 0, position: 'relative', overflow: 'hidden', outline: 'none' })

const verticalDivider = style({
  width: 1,
  flexShrink: 0,
  position: 'relative',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.08))',
  zIndex: 4,
})
const verticalGrabber = style({
  position: 'absolute',
  top: 0,
  bottom: 0,
  left: -3,
  width: 7,
  touchAction: 'none',
})

const horizontalDivider = style({
  height: 1,
  flexShrink: 0,
  position: 'relative',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.08))',
  zIndex: 4,
})
const horizontalGrabber = style({
  position: 'absolute',
  left: 0,
  right: 0,
  top: -3,
  height: 7,
  touchAction: 'none',
})

const secondaryHeader = style(row, {
  height: 44,
  flexShrink: 0,
  alignItems: 'center',
  gap: 8,
  paddingInline: 16,
  backgroundColor: IS_NON_MAC_DESKTOP ? HEADER_BACKGROUND : undefined,
})

const dockHeader = style(row, {
  height: 36,
  flexShrink: 0,
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 8,
  paddingInline: 16,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.025), rgba(255, 255, 255, 0.025))',
})

const headerGroup = style(row, { alignItems: 'center', gap: 6, minWidth: 0 })
const identityCell = style(row, fill, { alignItems: 'center', minWidth: 0 })
const FIXED_GLYPH = { flexShrink: 0 }
const modeStrip = style(row, {
  flexShrink: 0,
  alignItems: 'center',
  gap: 2,
  padding: 2,
  borderRadius: 8,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))',
})
const modeButton = style(row, {
  alignItems: 'center',
  gap: 5,
  height: 26,
  paddingInline: 8,
  borderRadius: 6,
  borderWidth: 0,
  backgroundColor: { default: 'transparent', hover: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.08))' },
  color: 'var(--color10)',
})
const modeButtonActive = style(modeButton, {
  backgroundColor: { default: 'light-dark(#ffffff, rgba(255, 255, 255, 0.14))' },
  color: 'var(--color12)',
})
const modeLabel = style(textSize[2], { fontWeight: '500' })
const dockTitle = style(textSize[2], singleLine, { fontWeight: '500', color: 'var(--color11)' })
const targetSlug = style(textSize[2], singleLine, { color: 'var(--color10)' })
const closeBtn = style(smallButton, {
  width: 28,
  height: 28,
  padding: 0,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 6,
  opacity: { default: 0.45, hover: 0.85, active: 1 },
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})
const sessionMenuBtn = style(row, {
  height: 28,
  minWidth: 0,
  maxWidth: '100%',
  alignItems: 'center',
  gap: 6,
  paddingInline: 9,
  borderRadius: 6,
  borderWidth: 0,
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.08))',
    hover: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.12))',
  },
  color: 'var(--color12)',
})
const sessionMenuLabel = style(textSize[2], singleLine, {
  fontWeight: '500',
  color: 'var(--color12)',
})
const formWrap = style(column, { padding: 20, gap: 12, maxWidth: 480 })
const formTitle = style(textSize[4], { fontWeight: '600', color: 'var(--color12)' })
const formHint = style(textSize[2], { color: 'var(--color10)' })
const formError = style(textSize[2], { color: 'var(--red10)' })
const textInput = style({
  height: 34,
  paddingInline: 10,
  borderRadius: 8,
  borderWidth: 0,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
  color: 'var(--color12)',
  fontSize: 13,
  fontFamily: 'var(--f-family)',
})
const textArea = style({
  minHeight: 110,
  padding: 10,
  borderRadius: 8,
  borderWidth: 0,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
  color: 'var(--color12)',
  fontSize: 12.5,
  fontFamily: 'var(--f-mono, monospace)',
})
const primaryBtn = style(smallButton, {
  height: 32,
  paddingInline: 12,
  borderRadius: 8,
  backgroundColor: { default: 'var(--color12)', hover: 'var(--color11)' },
})
const primaryBtnLabel = style(textSize[2], { color: 'var(--color1)', fontWeight: '600' })

const PANE_MODES: readonly { kind: 'chat' | 'terminal' | 'diff'; label: string; Icon: typeof MessageSquare }[] = [
  { kind: 'chat', label: 'Chat', Icon: MessageSquare },
  { kind: 'terminal', label: 'Terminal', Icon: Terminal },
  { kind: 'diff', label: 'Diff', Icon: FileDiff },
]

// shared rAF-throttled pointer-capture drag helper with lostpointercapture cleanup
function startPointerDrag(
  event: { button: number; pointerId: number; currentTarget: EventTarget & HTMLElement; preventDefault(): void },
  onMoveValue: (moveEvent: PointerEvent) => void,
) {
  if (event.button !== 0) return
  event.preventDefault()
  const target = event.currentTarget
  target.setPointerCapture(event.pointerId)
  let pending: PointerEvent | null = null
  let rafId = 0
  const flush = () => {
    rafId = 0
    if (pending) {
      const next = pending
      pending = null
      onMoveValue(next)
    }
  }
  const onMove = (moveEvent: Event) => {
    pending = moveEvent as PointerEvent
    if (!rafId) rafId = requestAnimationFrame(flush)
  }
  const onEnd = (endEvent: Event) => {
    if (rafId) {
      cancelAnimationFrame(rafId)
      rafId = 0
    }
    if (pending) {
      onMoveValue(pending)
      pending = null
    } else if (endEvent.type === 'pointerup') {
      onMoveValue(endEvent as PointerEvent)
    }
    target.removeEventListener('pointermove', onMove)
    target.removeEventListener('pointerup', onEnd)
    target.removeEventListener('pointercancel', onEnd)
    target.removeEventListener('lostpointercapture', onEnd)
  }
  target.addEventListener('pointermove', onMove)
  target.addEventListener('pointerup', onEnd)
  target.addEventListener('pointercancel', onEnd)
  target.addEventListener('lostpointercapture', onEnd)
}

function AddCustomPaneForm({ onAdded }: { onAdded: (paneId: string) => void }) {
  const [kind, setKind] = useState<CustomPaneKind>('webview')
  const [title, setTitle] = useState('')
  const [source, setSource] = useState('')
  const [error, setError] = useState('')

  const submit = () => {
    const cleanTitle = title.trim()
    const cleanSource = source.trim()
    if (!cleanTitle) {
      setError('Give the pane a short title.')
      return
    }
    if (kind === 'webview' && !isSafeWebviewUrl(cleanSource)) {
      setError('Enter an http:// or https:// URL.')
      return
    }
    if (kind === 'markdown' && !cleanSource) {
      setError('Enter Markdown content for this pane.')
      return
    }
    const id = `pane-${Date.now().toString(36)}`
    registerCustomPane({ id, title: cleanTitle, kind, source: cleanSource })
    onAdded(id)
  }

  return (
    <div {...formWrap} data-testid="add-custom-pane-form">
      <span {...formTitle}>Pin companion pane</span>
      <span {...formHint}>Keep a local dev preview URL or Markdown reference beside your active chat.</span>
      <div {...modeStrip} style={{ alignSelf: 'flex-start' }}>
        <UI.Button
          {...(kind === 'webview' ? modeButtonActive : modeButton)}
          aria-pressed={kind === 'webview'}
          onClick={() => { setKind('webview'); setError('') }}
        >
          <span {...modeLabel}>Web URL</span>
        </UI.Button>
        <UI.Button
          {...(kind === 'markdown' ? modeButtonActive : modeButton)}
          aria-pressed={kind === 'markdown'}
          onClick={() => { setKind('markdown'); setError('') }}
        >
          <span {...modeLabel}>Markdown</span>
        </UI.Button>
      </div>
      <input
        {...textInput}
        aria-label="Pane title"
        placeholder={kind === 'webview' ? 'Local preview' : 'Release checklist'}
        value={title}
        onChange={(event) => setTitle(event.currentTarget.value)}
      />
      {kind === 'webview' ? (
        <input
          {...textInput}
          aria-label="Pane URL"
          placeholder="http://localhost:3000"
          value={source}
          onChange={(event) => setSource(event.currentTarget.value)}
        />
      ) : (
        <textarea
          {...textArea}
          aria-label="Pane Markdown"
          placeholder={'## Notes\n- Check desktop split layout'}
          value={source}
          onChange={(event) => setSource(event.currentTarget.value)}
        />
      )}
      {error ? <span {...formError} role="alert">{error}</span> : null}
      <div {...headerGroup}>
        <UI.Button {...primaryBtn} onClick={submit}>
          <span {...primaryBtnLabel}>Pin pane</span>
        </UI.Button>
      </div>
    </div>
  )
}

// below this width the mode strip drops its labels so the session keeps the header
const COMPACT_HEADER_WIDTH = 500

// the pane's identity leads its header; the view switch and close follow it
function SecondaryPaneHeader({
  pane,
  pickerCards,
  primarySlug,
  alternateSessionId,
  paneIdentity,
}: {
  pane: SecondaryPane
  pickerCards: readonly OverviewCard[]
  primarySlug?: string | null
  alternateSessionId?: string
  paneIdentity?: ReactNode
}) {
  const secondarySession = useTeamMachineRosterSession(pane.kind === 'chat' ? pane.sessionId : undefined)
  const customPanes = useCustomPanes()
  const insets = useWorkspaceInsets()
  const [compact, setCompact] = useState(false)
  const measure = useSize((width) => setCompact(width < COMPACT_HEADER_WIDTH))

  const switchMode = (kind: 'chat' | 'terminal' | 'diff') => {
    if (kind !== 'chat') return openInSideSplit({ kind })
    const targetId = (pane.kind === 'chat' ? pane.sessionId : undefined) || alternateSessionId
    if (targetId) openInSideSplit({ kind: 'chat', sessionId: targetId })
  }

  let identity: ReactNode = null
  if (pane.kind === 'chat' && pickerCards.length > 0) {
    const activeCard = pickerCards.find((card) => card.sessionId === pane.sessionId)
    const activeLabel =
      activeCard?.session.slug || activeCard?.session.title || secondarySession?.slug || pane.sessionId
    identity = (
      <UI.Menu.Root>
        <UI.Menu.Trigger
          {...sessionMenuBtn}
          aria-label={`Secondary chat session, ${activeLabel}`}
          data-testid="workspace-secondary-session-picker"
        >
          <span {...sessionMenuLabel}>{activeLabel}</span>
          <ChevronDown size={13} color="color10" style={FIXED_GLYPH} />
        </UI.Menu.Trigger>
        {menuPopup({
          side: 'bottom',
          children: (
            <UI.Menu.Group className="tm-menu-scroll">
              <UI.Menu.RadioGroup
                value={pane.sessionId}
                onValueChange={(next) => {
                  if (next) openInSideSplit({ kind: 'chat', sessionId: next })
                }}
              >
                {pickerCards.map((card) => (
                  <UI.Menu.RadioItem key={card.sessionId} value={card.sessionId} className="tm-menu-item" closeOnClick>
                    {card.session.slug || card.session.title || card.sessionId}
                  </UI.Menu.RadioItem>
                ))}
              </UI.Menu.RadioGroup>
            </UI.Menu.Group>
          ),
        })}
      </UI.Menu.Root>
    )
  } else if (paneIdentity) {
    identity = paneIdentity
  } else if (pane.kind === 'board') {
    identity = <span {...sessionMenuLabel}>{CHAT_BOARD_TITLES[pane.board]}</span>
  } else if (pane.kind === 'terminal' && primarySlug) {
    identity = <span {...targetSlug}>{primarySlug}</span>
  }

  return (
    <div
      {...secondaryHeader}
      ref={measure}
      style={IS_MACOS && insets.top > 0 ? { marginTop: insets.top } : undefined}
    >
      <div {...identityCell}>{identity}</div>
      <div {...modeStrip} role="group" aria-label="Split pane view">
        {PANE_MODES.map(({ kind, label, Icon }) => {
          const active = pane.kind === kind
          return (
            <UI.Button
              key={kind}
              {...(active ? modeButtonActive : modeButton)}
              aria-label={compact ? label : undefined}
              aria-pressed={active}
              disabled={kind === 'chat' && !alternateSessionId && pane.kind !== 'chat'}
              data-testid={`split-mode-${kind}`}
              onClick={() => switchMode(kind)}
            >
              <Icon size={13} />
              {compact ? null : <span {...modeLabel}>{label}</span>}
            </UI.Button>
          )
        })}
        {customPanes.map((custom) => {
          const active = pane.kind === 'custom' && pane.paneId === custom.id
          return (
            <UI.Button
              key={custom.id}
              {...(active ? modeButtonActive : modeButton)}
              aria-pressed={active}
              onClick={() => openInSideSplit({ kind: 'custom', paneId: custom.id })}
            >
              <span {...modeLabel}>{custom.title}</span>
            </UI.Button>
          )
        })}
        <UI.Button
          {...(pane.kind === 'add-custom' ? modeButtonActive : modeButton)}
          aria-label="Pin custom pane"
          aria-pressed={pane.kind === 'add-custom'}
          data-testid="split-add-custom-pane"
          onClick={() => openInSideSplit({ kind: 'add-custom' })}
        >
          <Plus size={13} />
        </UI.Button>
      </div>
      <UI.Button {...closeBtn} aria-label="Close split pane" onClick={closeSideSplit}>
        <X size={15} />
      </UI.Button>
    </div>
  )
}

function WorkspaceSecondaryPane({
  activeSecondary,
  primarySessionId,
  sidebarCollapsed,
  onToggleExpand,
}: {
  activeSecondary: SecondaryPane
  primarySessionId: string
  sidebarCollapsed: boolean
  onToggleExpand?: () => void
}) {
  const overview = useShellOverviewCards()
  const primarySession = useTeamMachineRosterSession(primarySessionId || undefined)
  const customPanes = useCustomPanes()
  const insets = useWorkspaceInsets()

  const alternateSessionId = overview.cards.find((card) => card.sessionId !== primarySessionId)?.sessionId
  const activeCustomPane =
    activeSecondary.kind === 'custom'
      ? customPanes.find((pane) => pane.id === activeSecondary.paneId)
      : undefined

  // if the active custom pane was deleted elsewhere, cleanly fall back instead of showing an orphan view
  useEffect(() => {
    if (activeSecondary.kind === 'custom' && !activeCustomPane) {
      openInSideSplit({ kind: 'diff' })
    }
  }, [activeSecondary, activeCustomPane])

  const pickerCards = useMemo(() => {
    const top = overview.cards.slice(0, 24)
    if (activeSecondary.kind === 'chat' && !top.some((card) => card.sessionId === activeSecondary.sessionId)) {
      const active = overview.cards.find((card) => card.sessionId === activeSecondary.sessionId)
      if (active) return [active, ...top]
    }
    return top
  }, [overview.cards, activeSecondary])

  const secondaryInsets = useMemo(() => ({ ...insets, top: 0 }), [insets])
  const secondaryChatValue = useMemo(
    () => (activeSecondary.kind === 'chat' ? { selectedId: activeSecondary.sessionId, composerHeight: 16 } : null),
    [activeSecondary],
  )

  const header = (paneIdentity?: ReactNode) => (
    <SecondaryPaneHeader
      pane={activeSecondary}
      pickerCards={pickerCards}
      primarySlug={primarySession?.slug}
      alternateSessionId={alternateSessionId}
      paneIdentity={paneIdentity}
    />
  )

  if (activeSecondary.kind === 'share') {
    return (
      <div {...paneColumn} style={{ flex: 1 }} data-testid="workspace-secondary-pane">
        <ShareSplitPane
          key={activeSecondary.shareId}
          shareId={activeSecondary.shareId}
          sidebarCollapsed={sidebarCollapsed}
          onToggleExpand={onToggleExpand}
        />
      </div>
    )
  }

  return (
    <div {...paneColumn} style={{ flex: 1 }} data-testid="workspace-secondary-pane">
      {activeSecondary.kind === 'diff' ? null : header()}
      <div {...paneColumn} style={{ flex: 1 }}>
        {activeSecondary.kind === 'chat' && secondaryChatValue ? (
          <WorkspaceInsets.Provider value={secondaryInsets}>
            <WorkspaceChat.Provider value={secondaryChatValue}>
              <PaneConversationProvider sessionId={activeSecondary.sessionId}>
                <ChatPane sessionId={activeSecondary.sessionId} hideHeader routedSurface />
              </PaneConversationProvider>
            </WorkspaceChat.Provider>
          </WorkspaceInsets.Provider>
        ) : activeSecondary.kind === 'terminal' ? (
          <TerminalPane key={primarySessionId} sessionId={primarySessionId} windowMaterial={IS_MACOS} />
        ) : activeSecondary.kind === 'board' ? (
          <WorkspaceInsets.Provider value={secondaryInsets}>
            <ChatBoardPane key={primarySessionId} board={activeSecondary.board} sessionId={primarySessionId} />
          </WorkspaceInsets.Provider>
        ) : activeSecondary.kind === 'add-custom' ? (
          <AddCustomPaneForm onAdded={(paneId) => openInSideSplit({ kind: 'custom', paneId })} />
        ) : activeSecondary.kind === 'custom' && activeCustomPane ? (
          <CustomPaneView
            pane={activeCustomPane}
            onRemove={() => {
              removeCustomPane(activeCustomPane.id)
              openInSideSplit({ kind: 'diff' })
            }}
          />
        ) : (
          <SessionDiffPane sessionId={primarySessionId} header={header} />
        )}
      </div>
    </div>
  )
}

function focusElementInPane(container: HTMLDivElement | null) {
  if (!container) return
  const input = container.querySelector(
    'textarea:not([disabled]), input:not([disabled]):is([type="text"], [type="search"], :not([type]))',
  ) as HTMLElement | null
  input?.focus()
  if (!container.contains(document.activeElement)) container.focus()
}

export function WorkspaceSplitContainer({
  primarySessionId,
  collapsed,
  children,
}: {
  primarySessionId: string
  collapsed: boolean
  children: ReactNode
}) {
  const secondary = useSecondaryPane()
  const focused = useIsFocused()
  const ratio = useSplitRatio()
  const bottomOpen = useBottomTerminalOpen()
  const bottomHeight = useBottomTerminalHeight()
  const readSessions = useTeamMachineSessionsReader()
  const shell = useWorkspaceShellState()
  const sidebar = shell?.sidebar
  const openWindow = useWorkspaceWindow()

  const containerRef = useRef<HTMLDivElement>(null)
  const outerRef = useRef<HTMLDivElement>(null)
  const primaryRef = useRef<HTMLDivElement>(null)
  const secondaryRef = useRef<HTMLDivElement>(null)
  useToastPane(primaryRef, focused)

  useEffect(() => {
    if (collapsed || !focused) return
    return registerSplitPaneFocus((pane) => {
      setTimeout(() => focusElementInPane(pane === 'primary' ? primaryRef.current : secondaryRef.current), 0)
    })
  }, [collapsed, focused])

  const toggleExpand = useCallback(() => {
    if (!sidebar) return
    sidebar.set(!sidebar.collapsed)
  }, [sidebar])

  useCommand(
    'workspace.split.toggle',
    () => {
      const alternateSessionId = readSessions().find((row) => row.id !== primarySessionId)?.id
      toggleSideSplit(primarySessionId, alternateSessionId)
    },
    { enabled: !collapsed },
  )
  useCommand('workspace.split.close', () => {
    closeSideSplit()
    setTimeout(() => focusElementInPane(primaryRef.current), 0)
  }, {
    enabled: !collapsed && !!secondary,
  })
  useCommand('workspace.split.focus', toggleActiveSplitPane, {
    enabled: focused && !collapsed && !!secondary,
  })
  useCommand('workspace.split.expand', toggleExpand, {
    enabled: !collapsed && !!secondary && !!sidebar,
  })
  useCommand('workspace.split.popout', () => {
    if (!secondary) return
    if (secondary.kind === 'share') {
      openWindow({ kind: 'share', id: secondary.shareId })
      closeSideSplit()
    } else if (secondary.kind === 'chat') {
      openWindow({ kind: 'chat', id: secondary.sessionId })
      closeSideSplit()
    }
  }, {
    enabled: !collapsed && (secondary?.kind === 'share' || secondary?.kind === 'chat'),
  })
  useCommand('workspace.terminal.dock', () => toggleBottomTerminal(), {
    enabled: !collapsed,
  })

  // one tree in both widths, so crossing the breakpoint keeps the chat mounted
  const activeSecondary: SecondaryPane | null = collapsed ? null : secondary
  const primarySession = useTeamMachineRosterSession(
    bottomOpen && !collapsed && primarySessionId ? primarySessionId : undefined,
  )

  return (
    <div {...outerColumn} ref={outerRef} data-testid="workspace-split-outer">
      <div {...splitRow} ref={containerRef} data-testid="workspace-split-row">
        <div
          ref={primaryRef}
          tabIndex={-1}
          {...paneColumn}
          style={activeSecondary ? { width: `${ratio * 100}%`, flexShrink: 0 } : { flex: 1 }}
          onPointerDownCapture={activeSecondary ? () => setActiveSplitPane('primary') : undefined}
          onFocusCapture={activeSecondary ? () => setActiveSplitPane('primary') : undefined}
        >
          <ChatBoardOpener value={collapsed ? undefined : toggleBoardInSideSplit}>{children}</ChatBoardOpener>
        </div>

        {activeSecondary ? (
          <>
            <div {...verticalDivider}>
              <div
                {...verticalGrabber}
                role="separator"
                aria-orientation="vertical"
                aria-label="Resize split panes"
                onPointerDown={(event) => {
                  const box = containerRef.current?.getBoundingClientRect()
                  if (!box || box.width <= 0) return
                  startPointerDrag(event, (moveEvent) => {
                    setSplitRatio(clampSplitRatio((moveEvent.clientX - box.left) / box.width))
                  })
                }}
                onDoubleClick={() => setSplitRatio(DEFAULT_SPLIT_RATIO)}
              />
            </div>
            <div
              ref={secondaryRef}
              tabIndex={-1}
              {...paneColumn}
              style={{ flex: 1 }}
              onPointerDownCapture={() => setActiveSplitPane('secondary')}
              onFocusCapture={() => setActiveSplitPane('secondary')}
            >
              <WorkspaceSecondaryPane
                activeSecondary={activeSecondary}
                primarySessionId={primarySessionId}
                sidebarCollapsed={Boolean(sidebar?.collapsed)}
                onToggleExpand={sidebar ? toggleExpand : undefined}
              />
            </div>
          </>
        ) : null}
      </div>

      {bottomOpen && !collapsed ? (
        <>
          <div {...horizontalDivider}>
            <div
              {...horizontalGrabber}
              role="separator"
              aria-orientation="horizontal"
              aria-label="Resize bottom terminal"
              onPointerDown={(event) => {
                const box = outerRef.current?.getBoundingClientRect()
                if (!box) return
                startPointerDrag(event, (moveEvent) => {
                  setBottomTerminalHeight(clampBottomTerminalHeight(box.bottom - moveEvent.clientY))
                })
              }}
              onDoubleClick={() => setBottomTerminalHeight(DEFAULT_BOTTOM_TERMINAL_HEIGHT)}
            />
          </div>
          <div
            {...paneColumn}
            style={{ height: bottomHeight, flexShrink: 0 }}
            data-testid="workspace-bottom-terminal"
          >
            <div {...dockHeader}>
              <div {...headerGroup}>
                <Terminal size={13} />
                <span {...dockTitle}>
                  {primarySession?.slug ? `${primarySession.slug} terminal` : 'Terminal'}
                </span>
              </div>
              <UI.Button
                {...closeBtn}
                aria-label="Close bottom terminal"
                onClick={() => setBottomTerminalOpen(false)}
              >
                <X size={14} />
              </UI.Button>
            </div>
            <div {...paneColumn} style={{ flex: 1 }}>
              <TerminalPane key={primarySessionId} sessionId={primarySessionId} windowMaterial={IS_MACOS} />
            </div>
          </div>
        </>
      ) : null}
    </div>
  )
}

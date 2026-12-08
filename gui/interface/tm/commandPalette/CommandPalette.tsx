import { style, useCommand, usePathname, useRouter } from 'one'
import * as UI from 'one/ui'
import { Fragment, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'
import { isLive } from '~/features/tm/sessionView'
import { setAppThemeId, THEME_PRESETS, useAppThemeId } from '~/theme/tintThemes'
import { Command, FileDiff, MessageSquare, PanelLeft, PanelRight, Search, Terminal, X } from '~/interface/icons/lucide'
import { column, fill, row, scrollY, singleLine, textSize } from '~/interface/layout'
import { useShellOverviewCards } from '../useShellOverviewCards'
import { useWorkspaceWindow } from '../useWorkspaceWindow'
import { chatHref } from '../workspace/chats/chatUrl'
import { useCustomPanes } from '../workspace/paneRegistry'
import { navigateWorkspaceSection, workspaceCommandId, workspaceSections } from '../workspace/sections'
import { appleKeyboard, commandShortcut } from '../desktopCommands'
import {
  closeSideSplit,
  openInSideSplit,
  toggleActiveSplitPane,
  toggleBottomTerminal,
  toggleSideSplit,
  useSecondaryPane,
} from '../workspace/splitState'
import { filterFuzzy, type FuzzyResult } from './fuzzy'

type PaletteEntry = {
  id: string
  group: 'Actions' | 'Navigate' | 'Sessions' | 'Themes'
  label: string
  detail?: string
  keywords?: string[]
  shortcut?: string
  icon: 'command' | 'chat' | 'terminal' | 'diff' | 'split' | 'sidebar'
  run: () => void
  onSplit?: () => void
}

const backdrop = style({
  position: 'fixed',
  inset: 0,
  zIndex: 1200,
  display: 'flex',
  alignItems: 'flex-start',
  justifyContent: 'center',
  paddingTop: '12vh',
  paddingInline: 16,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.24), rgba(0, 0, 0, 0.56))',
  backdropFilter: 'blur(4px)',
})

const sheet = style(column, {
  width: '100%',
  maxWidth: 580,
  maxHeight: '68vh',
  borderRadius: 14,
  overflow: 'hidden',
  backgroundColor: 'light-dark(rgba(252, 252, 253, 0.96), rgba(32, 33, 37, 0.96))',
  boxShadow: '0 24px 64px rgba(0, 0, 0, 0.32)',
})

const searchRow = style(row, {
  height: 52,
  flexShrink: 0,
  alignItems: 'center',
  gap: 10,
  paddingInline: 16,
})

const searchInput = style({
  flex: 1,
  minWidth: 0,
  height: 36,
  borderWidth: 0,
  padding: 0,
  outline: 'none',
  backgroundColor: 'transparent',
  color: 'var(--color12)',
  fontFamily: 'var(--f-family)',
  fontSize: 15,
})

const listWrap = style(scrollY, { maxHeight: '52vh', minHeight: 0, paddingBottom: 8 })
const groupHeading = style(textSize[2], {
  display: 'block',
  fontWeight: '600',
  color: 'var(--color10)',
  paddingInline: 16,
  // every group opens with the same gap, the first one under the field included
  paddingTop: 12,
  paddingBottom: 4,
})

const itemRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 12,
  minHeight: 38,
  marginInline: 8,
  paddingInline: 8,
  paddingBlock: 6,
  borderRadius: 8,
  backgroundColor: { default: 'transparent', hover: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))' },
})
const itemRowActive = style(itemRow, {
  backgroundColor: { default: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.12))' },
})

const itemLeft = style(row, fill, { alignItems: 'center', gap: 10, minWidth: 0 })
const itemText = style(column, fill, { minWidth: 0, gap: 1 })
const itemTitle = style(textSize[3], singleLine, { color: 'var(--color12)', fontWeight: '500' })
const itemDetail = style(textSize[2], singleLine, { color: 'var(--color10)' })
const itemRight = style(row, { alignItems: 'center', gap: 6, flexShrink: 0 })

const kbd = style(textSize[2], {
  paddingInline: 6,
  paddingBlock: 2,
  borderRadius: 5,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.08))',
  color: 'var(--color10)',
  fontFamily: 'var(--f-mono, monospace)',
  fontSize: 11,
})

const splitActionBtn = style(row, {
  alignItems: 'center',
  gap: 4,
  height: 24,
  paddingInline: 7,
  borderRadius: 6,
  borderWidth: 0,
  backgroundColor: { default: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.08))', hover: 'light-dark(rgba(0, 0, 0, 0.10), rgba(255, 255, 255, 0.15))' },
  color: 'var(--color11)',
  fontSize: 11,
  fontWeight: '500',
})

const emptyState = style(column, {
  paddingBlock: 32,
  paddingInline: 16,
  alignItems: 'center',
  justifyContent: 'center',
})

const footer = style(row, {
  height: 36,
  flexShrink: 0,
  alignItems: 'center',
  justifyContent: 'space-between',
  paddingInline: 16,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.025), rgba(255, 255, 255, 0.03))',
  color: 'var(--color10)',
  fontSize: 11,
})

const footerHints = style(row, { alignItems: 'center', gap: 16 })

const iconBtn = style(row, {
  width: 26,
  height: 26,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 6,
  borderWidth: 0,
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
  color: 'var(--color10)',
})

function HighlightedText({
  text,
  ranges,
}: {
  text: string
  ranges: readonly (readonly [number, number])[]
}) {
  if (!ranges.length) return <>{text}</>
  const nodes = []
  let cursor = 0
  for (const [start, end] of ranges) {
    if (start > cursor) nodes.push(<Fragment key={`t-${cursor}`}>{text.slice(cursor, start)}</Fragment>)
    nodes.push(
      <strong key={`m-${start}`} style={{ fontWeight: 700, color: 'var(--color12)' }}>
        {text.slice(start, end)}
      </strong>,
    )
    cursor = end
  }
  if (cursor < text.length) nodes.push(<Fragment key={`t-${cursor}`}>{text.slice(cursor)}</Fragment>)
  return <>{nodes}</>
}

function EntryIcon({ kind }: { kind: PaletteEntry['icon'] }) {
  if (kind === 'chat') return <MessageSquare size={15} color="color10" />
  if (kind === 'terminal') return <Terminal size={15} color="color10" />
  if (kind === 'diff') return <FileDiff size={15} color="color10" />
  if (kind === 'split') return <PanelRight size={15} color="color10" />
  if (kind === 'sidebar') return <PanelLeft size={15} color="color10" />
  return <Command size={15} color="color10" />
}

type WorkspaceCommandPaletteProps = {
  activeSessionId: string
  toggleSidebar: () => void
  openNewChat: () => void
}

export function WorkspaceCommandPalette(props: WorkspaceCommandPaletteProps) {
  const [open, setOpen] = useState(false)
  const openRef = useRef(false)
  const previousFocusRef = useRef<HTMLElement | null>(null)

  const close = useCallback((restoreFocus = true) => {
    openRef.current = false
    setOpen(false)
    const previous = previousFocusRef.current
    previousFocusRef.current = null
    if (restoreFocus && previous && typeof previous.focus === 'function') {
      requestAnimationFrame(() => previous.focus())
    }
  }, [])

  const openPalette = useCallback(() => {
    previousFocusRef.current =
      typeof document !== 'undefined' && document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null
    openRef.current = true
    setOpen(true)
  }, [])

  const toggleOpen = useCallback(() => {
    if (openRef.current) close()
    else openPalette()
  }, [close, openPalette])

  useCommand('workspace.palette', toggleOpen)

  // mount the data subscriptions only while open so Zero updates never re-render a hidden palette
  return open ? <WorkspaceCommandPaletteDialog {...props} close={close} /> : null
}

function WorkspaceCommandPaletteDialog({
  activeSessionId,
  toggleSidebar,
  openNewChat,
  close,
}: WorkspaceCommandPaletteProps & { close: (restoreFocus?: boolean) => void }) {
  const [query, setQuery] = useState('')
  const [activeIndex, setActiveIndex] = useState(0)
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const listId = useId()

  const router = useRouter()
  const pathname = usePathname()
  const openedPathRef = useRef(pathname)
  const openWindow = useWorkspaceWindow()
  const overview = useShellOverviewCards()
  const secondary = useSecondaryPane()
  const activeThemeId = useAppThemeId()
  const customPanes = useCustomPanes()

  useEffect(() => {
    requestAnimationFrame(() => inputRef.current?.focus())
  }, [])

  useEffect(() => {
    if (pathname !== openedPathRef.current) close(false)
  }, [close, pathname])

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') return
    const onWindowKeyDown = (event: Event) => {
      const keyEvent = event as unknown as KeyboardEvent
      if (keyEvent.defaultPrevented || keyEvent.key !== 'Escape') return
      keyEvent.preventDefault()
      keyEvent.stopPropagation()
      close()
    }
    window.addEventListener('keydown', onWindowKeyDown, true)
    return () => window.removeEventListener('keydown', onWindowKeyDown, true)
  }, [close])

  const apple = appleKeyboard()
  const mod = apple ? '⌘' : 'Ctrl+'

  const entries = useMemo<PaletteEntry[]>(() => {
    const alternateId = overview.cards.find((card) => card.sessionId !== activeSessionId)?.sessionId
    const actions: PaletteEntry[] = [
      {
        id: 'action:new-chat',
        group: 'Actions',
        label: 'New Chat',
        keywords: ['start', 'launch', 'session', 'agent'],
        shortcut: commandShortcut('chat.new'),
        icon: 'chat',
        run: openNewChat,
      },
      {
        id: 'action:split-toggle',
        group: 'Actions',
        label: secondary ? 'Close Split View' : 'Split View Side by Side',
        detail: secondary ? 'Return to single pane' : 'Open a second chat, terminal, or diff beside this chat',
        keywords: ['split', 'columns', 'side', 'pane', 'compare'],
        shortcut: commandShortcut('workspace.split.toggle'),
        icon: 'split',
        run: () => (secondary ? closeSideSplit() : toggleSideSplit(activeSessionId, alternateId)),
      },
      ...(secondary ? [{
        id: 'action:split-focus',
        group: 'Actions' as const,
        label: 'Switch Split Focus',
        detail: 'Move keyboard focus between primary and secondary panes',
        keywords: ['split', 'focus', 'pane', 'switch', 'keyboard'],
        shortcut: commandShortcut('workspace.split.focus'),
        icon: 'split' as const,
        run: toggleActiveSplitPane,
      }] : []),
      ...(secondary && (secondary.kind === 'share' || secondary.kind === 'chat') ? [{
        id: 'action:split-popout',
        group: 'Actions' as const,
        label: 'Open Split Pane in New Window',
        detail: secondary.kind === 'share' ? 'Pop this share out into its own window' : 'Pop this split chat out into its own window',
        keywords: ['split', 'window', 'pop', 'detach', 'share'],
        shortcut: commandShortcut('workspace.split.popout'),
        icon: 'split' as const,
        run: () => {
          if (secondary.kind === 'share') openWindow({ kind: 'share', id: secondary.shareId })
          else openWindow({ kind: 'chat', id: secondary.sessionId })
          closeSideSplit()
        },
      }] : []),
      {
        id: 'action:split-diff',
        group: 'Actions',
        label: 'Open Session Diffs in Split View',
        keywords: ['diff', 'git', 'changes', 'commits', 'review'],
        icon: 'diff',
        run: () => openInSideSplit({ kind: 'diff' }),
      },
      {
        id: 'action:split-add-custom',
        group: 'Actions',
        label: 'Pin Custom Split Pane',
        detail: 'Pin a Markdown doc or local WebView URL beside your active chat',
        keywords: ['custom', 'pane', 'markdown', 'webview', 'preview', 'pin'],
        icon: 'split',
        run: () => openInSideSplit({ kind: 'add-custom' }),
      },
      {
        id: 'action:bottom-terminal',
        group: 'Actions',
        label: 'Toggle Bottom Terminal',
        keywords: ['terminal', 'pty', 'shell', 'dock', 'console'],
        shortcut: commandShortcut('workspace.terminal.dock'),
        icon: 'terminal',
        run: toggleBottomTerminal,
      },
      {
        id: 'action:sidebar',
        group: 'Actions',
        label: 'Toggle Sidebar',
        keywords: ['sidebar', 'collapse', 'panel', 'list'],
        shortcut: commandShortcut('workspace.sidebar'),
        icon: 'sidebar',
        run: toggleSidebar,
      },
      {
        id: 'action:settings',
        group: 'Actions',
        label: 'Open Settings',
        keywords: ['preferences', 'theme', 'appearance', 'skin', 'accounts', 'cloud'],
        shortcut: `${mod},`,
        icon: 'command',
        run: () => openWindow({ kind: 'settings' }),
      },
      ...customPanes.map((pane): PaletteEntry => ({
        id: `custom-pane:${pane.id}`,
        group: 'Actions',
        label: `Open Pane: ${pane.title}`,
        detail: pane.kind === 'webview' ? pane.source : 'Pinned Markdown pane',
        keywords: ['pane', 'custom', pane.kind, pane.title.toLowerCase()],
        icon: 'split',
        run: () => openInSideSplit({ kind: 'custom', paneId: pane.id }),
      })),
    ]

    const nav: PaletteEntry[] = workspaceSections.map((section) => ({
      id: `nav:${section.id}`,
      group: 'Navigate',
      label: `Go to ${section.label}`,
      keywords: [section.id, section.label.toLowerCase()],
      shortcut: commandShortcut(workspaceCommandId(section.id)),
      icon: 'command',
      run: () => void navigateWorkspaceSection(section.id, router.navigate),
    }))

    const sessions: PaletteEntry[] = overview.cards.slice(0, 40).map((card) => {
      const title = card.session.title || card.session.slug || card.sessionId
      const live = isLive(card.session)
      const detail = [card.session.slug, card.workspaceLabel, card.agentLabel, live ? 'live' : 'closed']
        .filter(Boolean)
        .join(', ')
      return {
        id: `session:${card.sessionId}`,
        group: 'Sessions',
        label: title,
        detail,
        keywords: [
          card.session.slug ?? '',
          card.sessionId,
          card.workspaceLabel,
          card.agentLabel,
          card.session.model ?? '',
        ],
        icon: 'chat',
        run: () => void router.push(chatHref(card.sessionId), { scroll: false }),
        onSplit: () => openInSideSplit({ kind: 'chat', sessionId: card.sessionId }),
      }
    })

    const themeEntries: PaletteEntry[] = THEME_PRESETS.map((preset) => ({
      id: `theme:${preset.id}`,
      group: 'Themes',
      label: `Theme: ${preset.name}`,
      detail: preset.id === activeThemeId ? `${preset.description}, active` : preset.description,
      keywords: ['theme', 'tint', 'color', 'appearance', preset.id, preset.name.toLowerCase()],
      icon: 'command',
      run: () => setAppThemeId(preset.id),
    }))

    return [...actions, ...nav, ...sessions, ...themeEntries]
  }, [activeSessionId, activeThemeId, customPanes, mod, openNewChat, openWindow, overview.cards, router, secondary, toggleSidebar])

  const results = useMemo<FuzzyResult<PaletteEntry>[]>(
    () =>
      filterFuzzy(entries, query, {
        text: (entry) => entry.label,
        keywords: (entry) => [entry.detail ?? '', ...(entry.keywords ?? [])],
        limit: 40,
      }),
    [entries, query],
  )

  const clampedIndex = results.length ? Math.min(activeIndex, results.length - 1) : 0
  const activeOptionId = results.length ? `${listId}-opt-${clampedIndex}` : undefined

  useEffect(() => {
    if (!activeOptionId || !listRef.current) return
    const activeEl = listRef.current.querySelector(`[id="${activeOptionId}"]`) as HTMLElement | null
    activeEl?.scrollIntoView?.({ block: 'nearest' })
  }, [activeOptionId])

  const execute = (entry: PaletteEntry, split = false) => {
    const keepsFocus = entry.id === 'action:sidebar' || entry.group === 'Themes'
    close(keepsFocus)
    if (split && entry.onSplit) entry.onSplit()
    else entry.run()
  }

  const onDialogKeyDown = (event: {
    key: string
    altKey: boolean
    ctrlKey?: boolean
    shiftKey?: boolean
    defaultPrevented?: boolean
    preventDefault(): void
    stopPropagation(): void
  }) => {
    if (event.defaultPrevented) return
    if (event.key === 'Escape') {
      event.preventDefault()
      event.stopPropagation()
      close()
      return
    }
    if (!results.length) {
      if (event.key === 'Tab') {
        event.preventDefault()
        inputRef.current?.focus()
      }
      return
    }
    if (event.key === 'ArrowDown' || (event.ctrlKey && event.key === 'n') || (event.key === 'Tab' && !event.shiftKey)) {
      event.preventDefault()
      setActiveIndex((prev) => (prev + 1) % results.length)
    } else if (event.key === 'ArrowUp' || (event.ctrlKey && event.key === 'p') || (event.key === 'Tab' && event.shiftKey)) {
      event.preventDefault()
      setActiveIndex((prev) => (prev - 1 + results.length) % results.length)
    } else if (event.key === 'PageDown') {
      event.preventDefault()
      setActiveIndex((prev) => Math.min(results.length - 1, prev + 8))
    } else if (event.key === 'PageUp') {
      event.preventDefault()
      setActiveIndex((prev) => Math.max(0, prev - 8))
    } else if (event.key === 'Home') {
      event.preventDefault()
      setActiveIndex(0)
    } else if (event.key === 'End') {
      event.preventDefault()
      setActiveIndex(results.length - 1)
    } else if (event.key === 'Enter') {
      event.preventDefault()
      const hit = results[clampedIndex]
      if (hit) execute(hit.item, event.altKey)
    }
  }

  const grouped: { group: PaletteEntry['group']; items: { result: FuzzyResult<PaletteEntry>; flatIndex: number }[] }[] = []
  const byGroup = new Map<PaletteEntry['group'], { result: FuzzyResult<PaletteEntry>; flatIndex: number }[]>()
  results.forEach((result, flatIndex) => {
    let bucket = byGroup.get(result.item.group)
    if (!bucket) {
      bucket = []
      byGroup.set(result.item.group, bucket)
      grouped.push({ group: result.item.group, items: bucket })
    }
    bucket.push({ result, flatIndex })
  })

  return (
    <div
      {...backdrop}
      role="dialog"
      aria-modal="true"
      aria-label="Command palette"
      data-testid="command-palette"
      onKeyDown={onDialogKeyDown}
      onClick={(event) => {
        if (event.target === event.currentTarget) close()
      }}
    >
      <div {...sheet}>
        <div {...searchRow}>
          <Search size={16} color="color10" />
          <input
            ref={inputRef}
            {...searchInput}
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-activedescendant={activeOptionId}
            placeholder="Jump to a session, run a command, or split view…"
            value={query}
            onChange={(event) => {
              setQuery(event.currentTarget.value)
              setActiveIndex(0)
            }}
            onKeyDown={onDialogKeyDown}
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
          />
          <UI.Button {...iconBtn} aria-label="Close command palette" onClick={() => close()}>
            <X size={15} />
          </UI.Button>
        </div>

        <div ref={listRef} id={listId} {...listWrap} role="listbox" aria-label="Commands and sessions">
          {grouped.length === 0 ? (
            <div {...emptyState}>
              <span {...itemDetail}>No matches for “{query}”</span>
            </div>
          ) : (
            grouped.map(({ group, items }) => (
              <div key={group}>
                <div {...groupHeading}>{group}</div>
                {items.map(({ result, flatIndex }) => {
                  const active = flatIndex === clampedIndex
                  const entry = result.item
                  return (
                    <div
                      key={entry.id}
                      id={`${listId}-opt-${flatIndex}`}
                      {...(active ? itemRowActive : itemRow)}
                      role="option"
                      aria-selected={active}
                      onPointerMove={() => {
                        if (activeIndex !== flatIndex) setActiveIndex(flatIndex)
                      }}
                      onClick={(event) => execute(entry, event.altKey)}
                    >
                      <div {...itemLeft}>
                        <EntryIcon kind={entry.icon} />
                        <div {...itemText}>
                          <span {...itemTitle}>
                            <HighlightedText text={entry.label} ranges={result.ranges} />
                          </span>
                          {entry.detail ? <span {...itemDetail}>{entry.detail}</span> : null}
                        </div>
                      </div>
                      <div {...itemRight}>
                        {entry.onSplit && active ? (
                          <UI.Button
                            {...splitActionBtn}
                            aria-label={`Open ${entry.label} in split view`}
                            onClick={(event) => {
                              event.stopPropagation()
                              execute(entry, true)
                            }}
                          >
                            <PanelRight size={12} />
                            <span>Split</span>
                          </UI.Button>
                        ) : null}
                        {entry.shortcut ? <span {...kbd}>{entry.shortcut}</span> : null}
                      </div>
                    </div>
                  )
                })}
              </div>
            ))
          )}
        </div>

        <div {...footer}>
          <div {...footerHints}>
            <span>↑↓ Navigate</span>
            <span>↵ Open</span>
            <span>{apple ? '⌥↵' : 'Alt+↵'} Open in Split</span>
          </div>
          <span>Esc Close</span>
        </div>
      </div>
    </div>
  )
}

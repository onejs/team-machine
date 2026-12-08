import { defineCommands, defineMenu } from 'one'
import { IS_MACOS, IS_WEB } from '~/features/tm/platform'
import { formatShortcutGlyphs } from './macPrefs'
import type { ShellTab } from './workspace/sections'

// written out rather than read from the sections, whose components import this table
const sectionCommands = {
  'workspace.chats': { label: 'Chats', shortcut: 'Mod+1' },
  'workspace.feed': { label: 'Feed', shortcut: 'Mod+2' },
  'workspace.dashboard': { label: 'Dashboard', shortcut: 'Mod+3' },
  'workspace.tasks': { label: 'Tasks', shortcut: 'Mod+4' },
  'workspace.code': { label: 'Code', shortcut: 'Mod+5' },
} as const satisfies Record<`workspace.${ShellTab}`, { label: string; shortcut: string }>

export const desktopCommands = {
  commands: defineCommands({
    'chat.new': { label: 'New Chat', shortcut: 'Mod+N' },
    'chat.previous': { label: 'Previous Chat', shortcut: 'Mod+[' },
    'chat.next': { label: 'Next Chat', shortcut: 'Mod+]' },
    ...sectionCommands,
    'workspace.palette': { label: 'Command Palette', shortcut: 'Mod+K' },
    'workspace.sidebar': { label: 'Toggle Sidebar', shortcut: 'Mod+Alt+S' },
    'workspace.split.toggle': { label: 'Split View', shortcut: 'Mod+\\' },
    'workspace.split.close': { label: 'Close Split Pane', shortcut: 'Mod+Shift+\\' },
    'workspace.split.focus': { label: 'Switch Split Focus', shortcut: 'Mod+Alt+\\' },
    'workspace.split.expand': { label: 'Expand Split Pane', shortcut: 'Mod+Alt+M' },
    'workspace.split.popout': { label: 'Open Split Pane in New Window', shortcut: 'Mod+Alt+O' },
    'workspace.terminal.dock': { label: 'Toggle Bottom Terminal', shortcut: 'Mod+J' },
    'terminal.detach': { label: 'Open Terminal in New Window', shortcut: 'Mod+Shift+T' },
  }),
  menu: defineMenu([
    { label: 'File', items: ['chat.new', 'terminal.detach', '-', 'standard:close'] },
    {
      label: 'View',
      items: [
        'workspace.palette',
        'workspace.sidebar',
        'workspace.split.toggle',
        'workspace.split.focus',
        'workspace.split.expand',
        'workspace.split.popout',
        'workspace.split.close',
        'workspace.terminal.dock',
        '-',
        ...Object.keys(sectionCommands) as (keyof typeof sectionCommands)[],
        '-',
        'chat.previous',
        'chat.next',
        '-',
        'standard:view',
      ],
    },
  ]),
}

type DesktopCommandId = keyof typeof desktopCommands.commands

// a browser keeps New Window and Reopen Closed Tab for itself, so a tab binds these instead
export const webCommands = defineCommands({
  ...desktopCommands.commands,
  'chat.new': { label: 'New Chat', shortcut: 'Mod+Shift+O' },
  'terminal.detach': { label: 'Open Terminal in New Window', shortcut: 'Mod+Alt+T' },
  'settings.open': { label: 'Settings', shortcut: 'Mod+,' },
})

export const appleKeyboard = () =>
  IS_MACOS || (typeof navigator !== 'undefined' && /Mac|iPhone|iPad|iPod/.test(navigator.platform))

// the chord this window binds to a command, as its platform prints it: ⇧⌘O or Ctrl+Shift+O
export function commandShortcut(id: DesktopCommandId) {
  const spec = (IS_WEB ? webCommands : desktopCommands.commands)[id].shortcut
  if (appleKeyboard()) return formatShortcutGlyphs(spec)
  return spec.split('+').map((part) => part === 'Mod' ? 'Ctrl' : part.length === 1 ? part.toUpperCase() : part).join('+')
}

import { One } from 'one'
import { defineDesktop } from 'one/desktop'
import { ProcessInfo } from 'one/macos/Foundation'
import { configureMacLaunchStorage, readLastMacChatId } from '~/features/tm/macLaunchState'
import { fixtureRowsEnabled } from '~/features/tm/zeroClientHelpers'
import { desktopCommands } from '~/interface/tm/desktopCommands'

configureMacLaunchStorage(One.Storage)

const initialMainRoute = (() => {
  const envRoute = ProcessInfo.processInfo.environment.TM_INITIAL_ROUTE
  if (typeof envRoute === 'string' && envRoute.startsWith('/')) return envRoute
  if (!fixtureRowsEnabled()) {
    const lastChat = readLastMacChatId()
    if (lastChat) return `/session/${encodeURIComponent(lastChat)}`
  }
  return '/'
})()

export default defineDesktop({
  windows: {
    main: {
      route: initialMainRoute,
      size: [960, 720],
      minSize: [360, 320],
      titleBar: 'unifiedCompact',
      background: 'translucent',
      restore: true,
    },
    settings: {
      role: 'settings',
      route: '/settings',
      title: 'Team Machine Settings',
      titleBar: 'content',
      background: 'translucent',
      size: [780, 620],
      minSize: [640, 460],
      resizable: true,
    },
    terminal: {
      route: '/window/terminal/[id]',
      title: 'Terminal',
      titleBar: 'content',
      background: 'translucent',
      size: [720, 480],
    },
    help: {
      route: '/help',
      title: 'Team Machine Help',
      titleBar: 'unified',
      size: [560, 640],
      minSize: [420, 360],
      resizable: true,
    },
    chat: {
      route: '/window/chat/[id]',
      title: 'Chat',
      titleBar: 'unifiedCompact',
      background: 'translucent',
      size: [760, 620],
      minSize: [420, 360],
      resizable: true,
    },
    share: {
      route: '/window/share/[id]',
      title: 'Share',
      titleBar: 'unifiedCompact',
      background: 'translucent',
      size: [780, 660],
      minSize: [420, 360],
      resizable: true,
    },
  },
  commands: { ...desktopCommands.commands, 'help.show': { label: 'Team Machine Help', shortcut: 'Mod+?' } },
  menu: [...desktopCommands.menu, { label: 'Help', items: ['help.show'] }],
})

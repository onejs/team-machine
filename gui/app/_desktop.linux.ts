import { defineDesktop } from 'one/desktop'
import { desktopCommands } from '~/interface/tm/desktopCommands'

export default defineDesktop({
  windows: {
    main: {
      route: '/',
      size: [1120, 760],
      minSize: [420, 360],
      titleBar: 'unified',
      restore: true,
    },
    settings: {
      role: 'settings',
      route: '/settings',
      title: 'Team Machine Settings',
      size: [780, 620],
      minSize: [640, 460],
      resizable: true,
    },
    terminal: {
      route: '/window/terminal/[id]',
      title: 'Terminal',
      size: [720, 480],
    },
    help: {
      route: '/help',
      title: 'Team Machine Help',
      size: [560, 640],
      minSize: [420, 360],
      resizable: true,
    },
    chat: {
      route: '/window/chat/[id]',
      title: 'Chat',
      size: [760, 620],
      minSize: [420, 360],
      resizable: true,
    },
    share: {
      route: '/window/share/[id]',
      title: 'Share',
      size: [780, 660],
      minSize: [420, 360],
      resizable: true,
    },
  },
  // shortcuts only: a menu adds a gtk menu bar row above the app's own toolbar
  commands: desktopCommands.commands,
})

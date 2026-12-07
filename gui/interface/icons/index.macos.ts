import { Icons as BaseIcons } from './base'
import { sfSymbolIcon } from './sfSymbolIcon'

// lucide.macos.ts already draws the shared set as SF Symbols; these are the
// Mac's own picks where its section picker wants a different symbol
export const Icons = {
  ...BaseIcons,
  Chats: sfSymbolIcon('bubble.left'),
  Feed: sfSymbolIcon('tray'),
  Dashboard: sfSymbolIcon('gauge'),
}

export type { AppIconName } from './base'
export { symbolOf } from './icon'

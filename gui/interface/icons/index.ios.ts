import { Icons as BaseIcons } from './base'
import { sfSymbolIcon } from './sfSymbolIcon'

// the iPhone's own symbols for its tab bar
export const Icons = {
  ...BaseIcons,
  Chats: sfSymbolIcon('bubble.left.and.text.bubble.right'),
  Feed: sfSymbolIcon('newspaper'),
  Dashboard: sfSymbolIcon('gauge.with.dots.needle.67percent'),
  Tasks: sfSymbolIcon('checklist'),
  Code: sfSymbolIcon('chevron.left.forwardslash.chevron.right'),
  StepDone: sfSymbolIcon('checkmark.circle.fill'),
  StepActive: sfSymbolIcon('smallcircle.filled.circle'),
  StepPending: sfSymbolIcon('circle'),
}

export type { AppIconName } from './base'
export { symbolOf } from './icon'

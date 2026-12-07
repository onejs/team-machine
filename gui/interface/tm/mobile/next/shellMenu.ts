import { iOS } from 'one/ios'
import type { ComponentProps } from 'react'

// a native SwiftUI menu's rows and their one handler. the shell's bar over the
// tabs is SwiftUI throughout (react touches inside it were cancelled), so the
// home list hands its more menu over as data and the bar draws it.
export type ShellMenu = {
  items: ComponentProps<typeof iOS.Menu>['items']
  onAction: (id: string) => void
}

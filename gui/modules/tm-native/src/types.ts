import type { CSSProperties, HTMLAttributes } from 'react'

export type GhosttyTerminalTheme = {
  bg: string
  fg: string
  cursor: string
  ansi: string[]
  keyboard: 'light' | 'dark'
}

export type GhosttyTerminalViewRef = {
  feed: (base64: string) => void
  paste: () => void
  focus: () => void
  blur: () => void
}

export type GhosttyTerminalViewProps = {
  style?: CSSProperties
  onTouchStart?: HTMLAttributes<HTMLDivElement>['onTouchStart']
  active?: boolean
  fontSize?: number
  avoidKeyboard?: boolean
  showFloatingBar?: boolean
  theme?: GhosttyTerminalTheme
  onData?: (base64: string) => void
  onResize?: (cols: number, rows: number) => void
  onFocus?: (focused: boolean) => void
}

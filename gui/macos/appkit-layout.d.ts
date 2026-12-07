declare module '@tm/mac-glass' {
  import type { ReactElement, ReactNode } from 'react'
  import type { InlineStyle } from 'one/style'

  type SurfaceProps = { style?: InlineStyle; testID?: string }

  export function AppKitGlass(props: SurfaceProps & {
    children: ReactNode
    radius: number
    interactive?: boolean
  }): ReactElement

  export function AppKitGlassButton(props: SurfaceProps & {
    label: string
    systemImage: string
    onPress(): void
  }): ReactElement
}

declare module '@tm/mac-split' {
  import type { ReactElement, ReactNode } from 'react'
  export function MacSplitContainer(props: {
    sidebar: ReactNode
    sidebarHeader?: ReactNode
    sidebarHeaderHeight?: number
    sidebarCollapsed?: boolean
    content: ReactNode
    sidebarWidth: number
    minSidebarWidth: number
    maxSidebarWidth: number
    chrome?: { role: 'split'; sidebarCollapsed: boolean }
    onEvent(message: { event: string; payload: Record<string, unknown> }): void
  }): ReactElement
}

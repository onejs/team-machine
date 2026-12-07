import type { RefObject } from 'react'
import type { MiniWebViewHandle, MiniWebViewNavigationState } from './miniWebViewTypes'

export type MiniWebViewPageHandle = MiniWebViewHandle & { reload(): void }

export type MiniWebViewPageProps = {
  ref: RefObject<MiniWebViewPageHandle | null>
  url: string
  inset: { top: number; right: number; bottom: number; left: number }
  openLinksExternally?: boolean
  onNavigationStateChange?: (state: MiniWebViewNavigationState) => void
  onLoadStart(): void
  onLoadEnd(): void
  onError(description: string): void
  onHttpError(statusCode: number): void
  onScroll?: (offset: { x: number; y: number }) => void
}

export const miniWebViewPageStyle = { flex: 1, backgroundColor: '#fff' }

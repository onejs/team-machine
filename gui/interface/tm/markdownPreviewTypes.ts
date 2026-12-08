import type { MarkdownProps } from 'one/markdown'
import type { RestoredScroll } from './restoredScroll'

export type MarkdownPreviewProps = {
  source: string
  topInset?: number
  bottomInset?: number
  transparent?: boolean
  fitContent?: boolean
  // inside a card: this padding on every side replaces the page insets.
  inset?: number
  renderBlock?: MarkdownProps['renderBlock']
  // where the preview's own scroller restores to; unused with fitContent, whose caller scrolls.
  scroll?: RestoredScroll
}

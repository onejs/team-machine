import { style } from 'one'
import * as UI from 'one/ui'
import { column, fill, row, scrollY, smallButton, textSize } from '~/interface/layout'
import { MarkdownPreview } from '../../MarkdownPreview'
import { MiniWebView } from '../../MiniWebView'
import { isSafeWebviewUrl, type CustomPaneSpec } from '../paneRegistry'

const root = style(column, fill, { minHeight: 0, minWidth: 0 })
const subbar = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  paddingInline: 16,
  paddingBlock: 8,
  borderBottom: '1px solid light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.06))',
  flexShrink: 0,
})
const meta = style(textSize[2], { color: 'var(--color10)' })
const removeBtn = style(smallButton, {
  height: 26,
  paddingInline: 8,
  borderRadius: 6,
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const removeLabel = style(textSize[2], { color: 'var(--color11)', fontWeight: '500' })
const markdownPad = style(column, { padding: 16, gap: 12 })
const muted = style(textSize[3], { color: 'var(--color10)', padding: 16 })

export function CustomPaneView({ pane, onRemove }: { pane: CustomPaneSpec; onRemove?: () => void }) {
  return (
    <div {...root}>
      <div {...subbar}>
        <span {...meta}>{pane.kind === 'webview' ? pane.source : 'Pinned Markdown pane'}</span>
        {onRemove ? (
          <UI.Button {...removeBtn} onClick={onRemove}>
            <span {...removeLabel}>Unpin</span>
          </UI.Button>
        ) : null}
      </div>
      {pane.kind === 'webview' ? (
        isSafeWebviewUrl(pane.source) ? (
          <div {...root}>
            <MiniWebView url={pane.source} />
          </div>
        ) : (
          <span {...muted}>Invalid pane URL: only http and https URLs are allowed.</span>
        )
      ) : (
        <div {...scrollY}>
          <div {...markdownPad}>
            <MarkdownPreview source={pane.source} />
          </div>
        </div>
      )}
    </div>
  )
}

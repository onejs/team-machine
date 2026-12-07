import type { ReactNode } from 'react'
import * as UI from 'one/ui'
import './one-ui-menu.css'

// one popup for every session glyph: a trigger names it and the host draws it
const sessionMetaHints = UI.Tooltip.createHandle<string>()

export function SessionMetaHintHost() {
  return (
    <UI.Tooltip.Root handle={sessionMetaHints}>
      {({ payload }) => (
        <UI.Tooltip.Popup className="tm-hint" sideOffset={6}>
          {payload}
        </UI.Tooltip.Popup>
      )}
    </UI.Tooltip.Root>
  )
}

export function SessionMetaHint({ hint, children }: { hint: string; children: ReactNode }) {
  return (
    <UI.Tooltip.Trigger handle={sessionMetaHints} payload={hint} render={<span style={{ display: 'flex', alignSelf: 'stretch', alignItems: 'center' }} />}>
      {children}
    </UI.Tooltip.Trigger>
  )
}

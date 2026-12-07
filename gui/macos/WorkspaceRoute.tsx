import { style, useRouter } from 'one'
import * as UI from 'one/ui'
import type { ReactNode } from 'react'
import { column, fill, row, smallButton, textSize } from '~/interface/layout'

const workspace = style(column, fill)
const toolbar = style(row, {
  height: 48,
  alignItems: 'center',
  gap: 12,
  paddingInline: 12,
})
const titleText = style(textSize.true, { fontWeight: '600' })

export function WorkspaceRoute({ title, children }: { title: string; children: ReactNode }) {
  const router = useRouter()
  return (
    <div {...workspace}>
      <div {...toolbar}>
        <UI.Button {...smallButton} aria-label="Back" onClick={router.back}>Back</UI.Button>
        <span {...titleText}>{title}</span>
      </div>
      {children}
    </div>
  )
}

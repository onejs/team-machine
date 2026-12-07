import { style } from 'one'
import * as UI from 'one/ui'
import { Megaphone } from '~/interface/icons/lucide'
import { Suspense, lazy, memo, useCallback, useState } from 'react'
import { sidebarHeaderButton } from './workspace/sidebarBandStyle'
import { useOwnerStatusPolicies } from '~/features/policy/ownerStatusModel'

const LazyOwnerStatusSheet = lazy(() =>
  import('./OwnerStatusSheet').then((m) => ({ default: m.OwnerStatusSheet })),
)

// same quiet square button as new chat and settings
const action = style(sidebarHeaderButton, {
  width: 30,
  minWidth: 30,
})

// the standing status notes and the popover/sheet that edits them, for a caller that draws its own button
export function useOwnerStatusSheet() {
  const [open, setOpen] = useState(false)
  const [anchor, setAnchor] = useState<HTMLElement | null>(null)
  const { standing } = useOwnerStatusPolicies()
  return {
    count: standing.length,
    open: useCallback(() => setOpen((current) => !current), []),
    close: useCallback(() => setOpen(false), []),
    setAnchor,
    sheet: open ? (
      <Suspense fallback={null}>
        <LazyOwnerStatusSheet open={open} onOpenChange={setOpen} anchor={anchor} />
      </Suspense>
    ) : null,
  }
}

export const OwnerStatusAction = memo(function OwnerStatusAction() {
  const { count, open, setAnchor, sheet } = useOwnerStatusSheet()
  return (
    <>
      <UI.Button
        ref={setAnchor}
        {...action}
        data-testid="owner-status-button"
        aria-label={count > 0 ? `Status notes, ${count}` : 'Status notes'}
        onClick={open}
      >
        <Megaphone size={15} color="color11" />
      </UI.Button>
      {sheet}
    </>
  )
})

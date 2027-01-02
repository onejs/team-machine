import { systemColor, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { startTransition, useCallback, useEffect, useState, type ComponentProps, type ReactNode } from 'react'
import type { SheetAction } from './dialogTypes'
import { useHeldValue } from './mobile/useStableMenuActions'
import { SheetSides } from '~/interface/platform/SheetSides'

const Swift = iOS
const ACTIVE_LEADING_STYLE = { buttonStyle: 'borderedProminent', tint: systemColor.systemBlue } as const
const LIVE_ACTION_STYLE = { buttonStyle: 'borderedProminent', tint: systemColor.systemRed } as const
const DETENTS = {
  form: ['medium', 'large'],
  compact: [{ height: 260 }, 'large'],
  large: ['large'],
} as const

type Detent = ComponentProps<typeof Swift.Sheet>['selectedDetent']

type SheetContent = {
  title: string
  principal?: ReactNode
  dismiss: 'cancel' | 'done'
  closeLabel: string
  closeTestID?: string
  onBack?: () => void
  leading?: { label: string; systemImage: SFSymbolName; active?: boolean; testID?: string; onPress: () => void }
  confirm?: { label: string; disabled: boolean; testID?: string; onPress: () => void }
  // one more action beside confirm
  action?: SheetAction
  children: ReactNode
}

// a SwiftUI sheet around a native form: system detents and grabber, and a
// navigation bar carrying the title and its dismiss and confirm buttons. a
// sheet that only shows something dismisses with Done at the trailing edge;
// one that edits cancels at the leading edge.
export function NativeFormSheet({
  open,
  onOpenChange,
  onDismiss,
  title,
  size = 'form',
  grouped = size !== 'large',
  principal,
  dismiss = 'cancel',
  closeLabel = 'Cancel',
  closeTestID,
  onBack,
  leading,
  confirm,
  action,
  children,
}: {
  open: boolean
  // user is a toolbar button; presented is the sheet binding, including a competing presenter.
  onOpenChange: (open: boolean, reason?: 'user' | 'presented') => void
  onDismiss?: () => void
  title: string
  size?: keyof typeof DETENTS
  // the content is a form of cards.
  grouped?: boolean
  // replaces the bar's title, as a title menu does.
  principal?: ReactNode
  dismiss?: 'cancel' | 'done'
  closeLabel?: string
  closeTestID?: string
  onBack?: () => void
  // an action at the leading edge of a sheet that dismisses with Done.
  leading?: { label: string; systemImage: SFSymbolName; active?: boolean; testID?: string; onPress: () => void }
  confirm?: { label: string; disabled: boolean; testID?: string; onPress: () => void }
  // one more action beside confirm
  action?: SheetAction
  children: ReactNode
}) {
  const [presentation, setPresentation] = useState({ open, revision: 0 })
  const { revision } = presentation
  const [detent, setDetent] = useState<Detent>(DETENTS[size][0])
  if (open !== presentation.open) {
    setPresentation({ open, revision: open ? revision + 1 : revision })
    if (open) setDetent(DETENTS[size][0])
  }
  // the native dismissal can commit before the caller's close update.
  const [dismissedRevision, setDismissedRevision] = useState(-1)
  const finishDismissal = useCallback(() => {
    startTransition(() => setDismissedRevision((previous) => Math.max(previous, revision)))
  }, [revision])
  const dismissed = !open && dismissedRevision === revision
  const live: SheetContent = { title, principal, dismiss, closeLabel, closeTestID, onBack, leading, confirm, action, children }
  const active = useHeldValue<SheetContent | undefined>(
    (previous) => (open ? live : dismissed ? undefined : previous),
    [action, children, closeLabel, closeTestID, confirm, dismiss, dismissed, leading, onBack, open, principal, title],
  )
  // if UIKit drops a dismissal callback (for instance after a competing
  // presentation), unmount once the slide window passes so no sheet host stays behind.
  const waitingForDismiss = !open && active !== undefined
  useEffect(() => {
    if (waitingForDismiss) {
      const timer = setTimeout(finishDismissal, 750)
      return () => clearTimeout(timer)
    }
    if (dismissed) onDismiss?.()
  }, [dismissed, finishDismissal, onDismiss, waitingForDismiss])
  if (!active) return null
  const close = () => onOpenChange(false, 'user')
  const selected = size === 'large' ? 'large' : detent
  return (
    <Swift.Sheet
      isPresented={open}
      revision={revision}
      onIsPresentedChange={(next) => onOpenChange(next, 'presented')}
      onDismiss={finishDismissal}
      presentationDetents={DETENTS[size]}
      selectedDetent={selected}
      onSelectedDetentChange={setDetent}
      // glass sets the cards off until the sheet is full height, where the system turns it white.
      // a compact sheet is only text, which glass leaves unreadable over a dark screen
      presentationBackground={size === 'compact' ? systemColor.systemBackground
        : grouped && selected === 'large' ? systemColor.systemGroupedBackground : undefined}
      presentationDragIndicator="visible"
      presentationContentInteraction="scrolls"
    >
      {/* the closed Duo stands icon buttons in its side column, so a form with any stays clear of it */}
      {active.dismiss === 'done' && !active.onBack && !active.leading && !active.confirm ? <SheetSides /> : null}
      <Swift.NavigationStack
        style={{ flex: 1 }}
        swiftStyle={{
          navigationTitleWithText: active.title,
          navigationBarTitleDisplayMode: 'inline',
          // one runs a presented sheet's content under the home indicator and gives a
          // form that reaches into it a bottom content margin, but the stack lays its
          // root out inside the safe area, so the form would stop above the indicator, and
          // short of the bar's buttons beside a side strip.
          ignoresSafeAreaWithRegionsAndEdgesAndAlignment: { regions: 'container', edges: 'all', alignment: null },
        }}
      >
        <Swift.Toolbar>
          {active.principal ? <Swift.ToolbarItem placement="principal">{active.principal}</Swift.ToolbarItem> : null}
          {active.dismiss === 'cancel' || active.onBack ? (
            <Swift.ToolbarItem placement="cancellationAction">
              <Swift.Button
                testID={active.closeTestID}
                label={active.onBack ? 'Back' : active.closeLabel}
                systemImage={active.onBack ? 'chevron.left' : 'xmark'}
                buttonRole={active.onBack ? undefined : 'cancel'}
                onPress={active.onBack ?? close}
              />
            </Swift.ToolbarItem>
          ) : active.leading ? (
            <Swift.ToolbarItem placement="topBarLeading">
              <Swift.Button
                testID={active.leading.testID}
                label={active.leading.label}
                systemImage={active.leading.systemImage}
                swiftStyle={active.leading.active ? ACTIVE_LEADING_STYLE : undefined}
                onPress={active.leading.onPress}
              />
            </Swift.ToolbarItem>
          ) : null}
          {active.confirm ? (
            <Swift.ToolbarItem placement="confirmationAction">
              <Swift.Button
                testID={active.confirm.testID}
                label={active.confirm.label}
                systemImage="checkmark"
                buttonRole="confirm"
                swiftStyle={{ disabled: active.confirm.disabled }}
                onPress={active.confirm.onPress}
              />
            </Swift.ToolbarItem>
          ) : active.dismiss === 'done' ? (
            <Swift.ToolbarItem placement="confirmationAction">
              <Swift.Button testID={active.closeTestID} label="Done" buttonRole="confirm" onPress={close} />
            </Swift.ToolbarItem>
          ) : null}
          {active.action ? (
            <Swift.ToolbarItem placement="topBarTrailing">
              <Swift.Button
                testID={active.action.testID}
                label={active.action.label}
                systemImage={active.action.systemImage}
                swiftStyle={{ ...(active.action.live ? LIVE_ACTION_STYLE : null), disabled: active.action.disabled }}
                onPress={active.action.onPress}
              />
            </Swift.ToolbarItem>
          ) : null}
        </Swift.Toolbar>
        {active.children}
      </Swift.NavigationStack>
    </Swift.Sheet>
  )
}

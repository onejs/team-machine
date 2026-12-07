import { systemColor, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { startTransition, useCallback, useEffect, useReducer, type ReactNode } from 'react'
import { useHeldValue } from './mobile/useStableMenuActions'

const Swift = iOS
const ACTIVE_LEADING_STYLE = { buttonStyle: 'borderedProminent', tint: systemColor.systemBlue } as const
const DETENTS = {
  form: ['medium', 'large'],
  compact: [{ height: 260 }, 'large'],
  large: ['large'],
} as const

type SheetContent = {
  title: string
  principal?: ReactNode
  dismiss: 'cancel' | 'done'
  closeLabel: string
  closeTestID?: string
  onBack?: () => void
  leading?: { label: string; systemImage: SFSymbolName; active?: boolean; testID?: string; onPress: () => void }
  confirm?: { label: string; disabled: boolean; testID?: string; onPress: () => void }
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
  principal,
  dismiss = 'cancel',
  closeLabel = 'Cancel',
  closeTestID,
  onBack,
  leading,
  confirm,
  children,
}: {
  open: boolean
  // user is a toolbar button; presented is the sheet binding, including a competing presenter.
  onOpenChange: (open: boolean, reason?: 'user' | 'presented') => void
  onDismiss?: () => void
  title: string
  size?: keyof typeof DETENTS
  // replaces the bar's title, as a title menu does.
  principal?: ReactNode
  dismiss?: 'cancel' | 'done'
  closeLabel?: string
  closeTestID?: string
  onBack?: () => void
  // an action at the leading edge of a sheet that dismisses with Done.
  leading?: { label: string; systemImage: SFSymbolName; active?: boolean; testID?: string; onPress: () => void }
  confirm?: { label: string; disabled: boolean; testID?: string; onPress: () => void }
  children: ReactNode
}) {
  // callers clear their sheet's item on close, so keep what the open sheet
  // showed until UIKit finishes sliding it away, then unmount the host.
  const [dismissals, countDismissal] = useReducer((count: number) => count + 1, 0)
  const finishDismissal = useCallback(() => startTransition(countDismissal), [])
  const live: SheetContent = { title, principal, dismiss, closeLabel, closeTestID, onBack, leading, confirm, children }
  const held = useHeldValue<{ dismissals: number; content: SheetContent } | undefined>(
    (previous) => (open ? { dismissals, content: live } : previous?.dismissals === dismissals ? previous : undefined),
    [children, closeLabel, closeTestID, confirm, dismiss, dismissals, leading, onBack, open, principal, title],
  )
  // if UIKit drops a dismissal callback (for instance after a competing
  // presentation), unmount once the slide window passes so no sheet host stays behind.
  const waitingForDismiss = !open && held !== undefined
  useEffect(() => {
    if (waitingForDismiss) {
      const timer = setTimeout(finishDismissal, 750)
      return () => clearTimeout(timer)
    }
    if (!open && dismissals > 0) onDismiss?.()
  }, [dismissals, finishDismissal, onDismiss, open, waitingForDismiss])
  if (!held) return null
  const active = held.content
  const close = () => onOpenChange(false, 'user')
  return (
    <Swift.Sheet
      isPresented={open}
      onIsPresentedChange={(next) => onOpenChange(next, 'presented')}
      onDismiss={finishDismissal}
      presentationDetents={DETENTS[size]}
      presentationDragIndicator="visible"
      presentationContentInteraction="scrolls"
    >
      <Swift.NavigationStack
        style={{ flex: 1 }}
        swiftStyle={{
          navigationTitleWithText: active.title,
          navigationBarTitleDisplayMode: 'inline',
          // one runs a presented sheet's content under the home indicator and gives a
          // form that reaches into it a bottom content margin, but the stack lays its
          // root out inside the safe area, so the form would stop above the indicator.
          ignoresSafeAreaWithRegionsAndEdgesAndAlignment: { regions: 'container', edges: 'bottom', alignment: null },
        }}
      >
        <Swift.Toolbar>
          {active.principal ? <Swift.ToolbarItem placement="principal">{active.principal}</Swift.ToolbarItem> : null}
          {active.dismiss === 'cancel' ? (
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
        </Swift.Toolbar>
        {active.children}
      </Swift.NavigationStack>
    </Swift.Sheet>
  )
}

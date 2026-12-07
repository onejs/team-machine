import type { DialogAction } from '~/interface/tm/dialogTypes'

type DialogActionsProps = { leading?: DialogAction; secondary?: DialogAction; primary?: DialogAction }

export function DialogActions({ leading, secondary, primary }: DialogActionsProps) {
  return (
    <>
      {leading ? <DialogButton action={leading} /> : null}
      <div className="tm-dialog-footer-spacer" />
      {secondary ? <DialogButton action={secondary} /> : null}
      {primary ? <DialogButton action={primary} primary /> : null}
    </>
  )
}

function DialogButton({ action, primary }: { action: DialogAction; primary?: boolean }) {
  return (
    <button
      type="button"
      className="tm-dialog-button"
      data-primary={primary && !action.destructive ? '' : undefined}
      data-destructive={action.destructive ? '' : undefined}
      disabled={action.disabled}
      onClick={action.onPress}
    >
      {action.label}
    </button>
  )
}

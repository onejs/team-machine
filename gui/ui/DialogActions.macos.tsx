import { macOS } from 'one/macos'
import type { DialogAction } from '~/interface/tm/dialogTypes'

type DialogActionsProps = { leading?: DialogAction; secondary?: DialogAction; primary?: DialogAction }

const BUTTON = { minWidth: 84, height: 28 }

// AppKit push buttons, cancel before the default button as in every Mac dialog
export function DialogActions({ leading, secondary, primary }: DialogActionsProps) {
  return (
    <>
      {leading ? (
        <macOS.Button title={leading.label} disabled={leading.disabled} onPress={leading.onPress} style={BUTTON} />
      ) : null}
      <div className="tm-dialog-footer-spacer" />
      {secondary ? (
        <macOS.Button title={secondary.label} disabled={secondary.disabled} onPress={secondary.onPress} style={BUTTON} />
      ) : null}
      {primary ? (
        <macOS.Button title={primary.label} prominent disabled={primary.disabled} onPress={primary.onPress} style={BUTTON} />
      ) : null}
    </>
  )
}

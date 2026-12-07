import { style } from 'one'
import { useRef, useState, useSyncExternalStore } from 'react'
import { column } from '~/interface/layout'
import { Dialog, type DialogAction } from '~/ui/Dialog'
import { DialogField } from '~/ui/DialogField'
import type { AlertButton } from './alert'
import { currentAlert, finishAlert, subscribeAlerts, type PendingAlert } from './alertQueue'

const choices = style(column, { gap: 'var(--c-space-2)' })
const choiceButton = style({ width: '100%' })
const promptInput = style({
  flex: 1,
  height: 34,
  paddingInline: 10,
  border: 0,
  outline: 0,
  background: 'transparent',
  color: 'var(--color12)',
  fontFamily: 'var(--f-family)',
  fontSize: 14,
})

// presents Alert.alert and Alert.prompt in the shared Dialog on web, Mac and
// Android; iOS shows the system alert (alert.ios.ts) and never queues one
export function AlertHost() {
  const alert = useSyncExternalStore(subscribeAlerts, currentAlert, currentAlert)
  // the last alert keeps its content while the dialog runs its exit
  const shown = useRef<PendingAlert | undefined>(undefined)
  if (alert) shown.current = alert
  const content = shown.current
  if (!content) return null
  return <AlertDialog key={content.id} alert={content} open={alert?.id === content.id} />
}

function AlertDialog({ alert, open }: { alert: PendingAlert; open: boolean }) {
  const [value, setValue] = useState(alert.input?.initialValue ?? '')
  const cancel = alert.buttons.find((button) => button.style === 'cancel')
  const actions = alert.buttons.filter((button) => button !== cancel)
  const preferred = actions.find((button) => button.isPreferred) ?? actions[0]
  const listed = actions.length > 2

  const press = (button: AlertButton | undefined) => {
    finishAlert(alert.id)
    if (button) button.onPress?.(alert.input ? value : undefined)
    else alert.onDismiss?.()
  }
  const action = (button: AlertButton): DialogAction => ({
    label: button.text ?? 'OK',
    destructive: button.style === 'destructive',
    onPress: () => press(button),
  })
  const leading = !listed ? actions.find((button) => button !== preferred) : undefined

  const body = alert.input ? (
    <DialogField>
      <input
        {...promptInput}
        type={alert.input.secure ? 'password' : 'text'}
        value={value}
        autoCapitalize="none"
        autoCorrect="off"
        onChange={(event) => setValue(event.currentTarget.value)}
        onKeyDown={(event) => {
          if (event.key === 'Enter') press(preferred)
        }}
      />
    </DialogField>
  ) : listed ? (
    <div {...choices}>
      {actions.map((button, index) => (
        <button
          key={index}
          type="button"
          className={`tm-dialog-button ${choiceButton.className}`}
          data-destructive={button.style === 'destructive' ? '' : undefined}
          onClick={() => press(button)}
        >
          {button.text}
        </button>
      ))}
    </div>
  ) : undefined

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) press(cancel)
      }}
      role="alertdialog"
      title={alert.title}
      subtitle={alert.message}
      dismissable={alert.cancelable || !!cancel}
      width={400}
      leading={leading ? action(leading) : undefined}
      secondary={cancel ? action(cancel) : undefined}
      primary={!listed && preferred ? action(preferred) : undefined}
    >
      {body}
    </Dialog>
  )
}

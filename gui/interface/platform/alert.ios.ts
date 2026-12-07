import { iOS } from 'one/ios'
import type { AlertButton, AppAlert } from './alert'

type AlertOptions = Parameters<typeof iOS.presentAlert>[0]

function show(options: AlertOptions, buttons?: AlertButton[]) {
  void iOS.presentAlert({
    ...options,
    actions: buttons?.map(({ text, style, isPreferred }, index) => ({
      id: String(index),
      label: text ?? '',
      role: style === 'default' ? undefined : style,
      preferred: isPreferred,
    })),
  }).then(([id, value]) => {
    buttons?.[Number(id)]?.onPress?.(typeof value === 'string' ? value : undefined)
  })
}

export const Alert: AppAlert = {
  alert(title, message, buttons) {
    show({ title, message }, buttons)
  },
  prompt(title, message, buttons, kind = 'plain-text', initialValue) {
    show({ title, message, input: { kind, initialValue } }, buttons)
  },
}

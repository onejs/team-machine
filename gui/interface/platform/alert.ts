import { pushAlert } from './alertQueue'

export type AlertButton = {
  text?: string
  style?: 'default' | 'cancel' | 'destructive'
  isPreferred?: boolean
  onPress?: (value?: string) => void
}

export type AppAlert = {
  alert(
    title: string,
    message?: string,
    buttons?: AlertButton[],
    options?: { cancelable?: boolean; onDismiss?: () => void },
  ): void
  prompt(
    title: string,
    message?: string,
    buttons?: AlertButton[],
    kind?: 'plain-text' | 'secure-text',
    initialValue?: string,
  ): void
}

export const Alert: AppAlert = {
  alert(title, message, buttons, options) {
    pushAlert({
      title,
      message,
      buttons: buttons?.length ? buttons : [{ text: 'OK' }],
      cancelable: options?.cancelable ?? true,
      onDismiss: options?.onDismiss,
    })
  },
  prompt(title, message, buttons, kind, initialValue) {
    pushAlert({
      title,
      message,
      buttons: buttons?.length ? buttons : [{ text: 'Cancel', style: 'cancel' }, { text: 'OK' }],
      cancelable: true,
      input: { secure: kind === 'secure-text', initialValue: initialValue ?? '' },
    })
  },
}

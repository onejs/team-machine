export type MiniToastAction = {
  label: string
  onPress: () => void
  dismissOnPress?: boolean
}

export type MiniToastOptions = {
  durationMs?: number
  action?: MiniToastAction
  secondaryAction?: MiniToastAction
  onDismiss?: () => void
}

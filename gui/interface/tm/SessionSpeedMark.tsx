import { Alert } from '~/interface/platform/alert'

export function confirmSessionSpeed(speed: string, apply: () => void) {
  if (speed !== 'ultrafast') {
    apply()
    return
  }
  Alert.alert('Enable Ultrafast?', undefined, [
    { text: 'Cancel', style: 'cancel' },
    { text: 'Enable', onPress: apply },
  ])
}

export function SessionSpeedMark({ speed, size = 14, color: overrideColor }: { speed?: string; size?: number; color?: string }) {
  const ultra = speed === 'ultrafast'
  const color = overrideColor ?? (ultra ? 'var(--red10)' : speed === 'fast' ? '#eab308' : 'var(--color10)')
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="currentColor" style={{ color }} aria-hidden>
      {ultra ? (
        <>
          <path d="M11 1 3 13h5L7 23l9-13h-5z" />
          <path d="m17 1-1 7h5l-8 13-1 2 11-13h-5z" />
        </>
      ) : <path d="M13 1 4 13h7l-1 10 10-13h-7z" />}
    </svg>
  )
}

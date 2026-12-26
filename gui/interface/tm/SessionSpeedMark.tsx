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

const FAST_BOLT = ['M13 1 4 13h7l-1 10 10-13h-7z']
const ULTRAFAST_BOLTS = ['M11 1 3 13h5L7 23l9-13h-5z', 'm17 1-1 7h5l-8 13-1 2 11-13h-5z']

// outlined, it stays readable drawn small over a logo, where only the color tells the speeds apart
export function SessionSpeedMark({ speed, size = 14, outlined }: { speed?: string; size?: number; outlined?: boolean }) {
  const ultra = speed === 'ultrafast'
  const color = ultra ? 'var(--red10)' : speed === 'fast' ? '#eab308' : 'var(--color10)'
  const bolts = ultra && !outlined ? ULTRAFAST_BOLTS : FAST_BOLT
  return (
    <svg width={size} height={size} viewBox={outlined ? '-3 -3 30 30' : '0 0 24 24'} style={{ display: 'block', color }} aria-hidden>
      {outlined ? bolts.map((d) => (
        <path key={`outline ${d}`} d={d} fill="var(--background)" stroke="var(--background)" strokeWidth={6} strokeLinejoin="round" />
      )) : null}
      {bolts.map((d) => <path key={d} d={d} fill="currentColor" />)}
    </svg>
  )
}

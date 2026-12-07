import { One } from 'one'
import { nowMs } from './now'

export {
  ZERO_FOREGROUND_REMINT_STALE_MS,
  shouldRemintAfterBackground,
} from './zeroForegroundRemintShared'

export function subscribeForegroundRemint(
  onForeground: (backgroundedAtMs: number) => void
): () => void {
  let backgroundedAt: number | null = null
  return One.AppState.subscribe((state) => {
    if (state === 'background' || state === 'inactive') {
      backgroundedAt = nowMs()
    } else if (state === 'active') {
      const at = backgroundedAt
      backgroundedAt = null
      if (at !== null) {
        onForeground(at)
      }
    }
  })
}

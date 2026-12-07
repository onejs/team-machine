export const nativeZeroEnabled = false

export const acquireNativeZero: typeof import('./useNativeZero.ios').acquireNativeZero = () => {
  throw new Error('Native Zero is unavailable on this platform')
}

export function rotateActiveNativeZeroEpochs(_force = false): boolean {
  return false
}

export function kickNativeZeroRetry(): void {}

export const useNativeZero: typeof import('./useNativeZero.ios').useNativeZero = () => undefined

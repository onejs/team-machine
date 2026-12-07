import { useLayoutEffect } from 'react'
import type { AppearancePreference } from './appearancePref'

declare function __peachCall(operation: 'setAppleAppearance', appearance: AppearancePreference): void

export function useNativeAppearance(appearance: AppearancePreference) {
  useLayoutEffect(() => {
    __peachCall('setAppleAppearance', appearance)
  }, [appearance])
}

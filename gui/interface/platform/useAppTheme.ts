import { useSystemScheme } from 'one'
import { useSyncExternalStore } from 'react'
import { appThemes } from '~/theme/themes'

let contrastQuery: MediaQueryList | undefined

function getContrastQuery() {
  return (contrastQuery ??= window.matchMedia('(prefers-contrast: more)'))
}

function subscribeToContrast(onChange: () => void) {
  const query = getContrastQuery()
  query.addEventListener('change', onChange)
  return () => query.removeEventListener('change', onChange)
}

export function useAppTheme() {
  const scheme = useSystemScheme() === 'dark' ? 'dark' : 'light'
  const highContrast = useSyncExternalStore(
    subscribeToContrast,
    () => getContrastQuery().matches,
    () => false,
  )
  const name: 'light' | 'dark' | 'light_highContrast' | 'dark_highContrast' = highContrast
    ? `${scheme}_highContrast`
    : scheme
  return appThemes[name]
}

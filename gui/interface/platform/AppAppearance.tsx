import '~/theme/one-ui.css'
import { useEffect, useMemo, type ReactNode } from 'react'
import { resolveThemeCssVars, useAppThemeId, useCustomTheme } from '~/theme/tintThemes'
import { APP_FROST, ShadowSchemeContext } from '../tm/style'
import { setAppTint } from './appTint'
import { useMaterialSurfaces } from './useMaterialSurfaces'
import { useSchemeWipe } from './SchemeWipe'

export function AppAppearance({ children, scheme }: { children: ReactNode; scheme: 'light' | 'dark' }) {
  const [shown, wipe] = useSchemeWipe(scheme)
  const themeId = useAppThemeId()
  const customTheme = useCustomTheme()
  // android's default theme reads material's roles, which settle after a scheme flip
  const material = useMaterialSurfaces()
  const themeVars = useMemo(
    () => resolveThemeCssVars(themeId, shown, customTheme),
    [themeId, shown, customTheme, material],
  )

  useEffect(() => {
    setAppTint(APP_FROST[shown])
  }, [shown])

  useEffect(() => {
    if (typeof document === 'undefined' || !document.documentElement?.style) return
    const rootStyle = document.documentElement.style
    if (!themeVars) return
    const entries = Object.entries(themeVars)
    for (const [key, value] of entries) rootStyle.setProperty(key, value)
    return () => {
      for (const [key] of entries) rootStyle.removeProperty(key)
    }
  }, [themeVars])

  return (
    <ShadowSchemeContext.Provider value={shown}>
      {children}
      {wipe}
    </ShadowSchemeContext.Provider>
  )
}

import { type SFSymbolName } from 'one'
import { macOS } from 'one/macos'
import { memo } from 'react'
import { useShadowScheme } from '~/interface/tm/style'
import { appThemes } from '~/theme/themes'
import { resolveThemeCssVars, useAppThemeId, useCustomTheme } from '~/theme/tintThemes'
import type { IconProps } from './icon'

const VAR_TOKEN = /^var\(--([A-Za-z][A-Za-z0-9]*)(?:,[^)]*)?\)$/

export function sfSymbolIcon(systemName: SFSymbolName, defaultThemeColor = 'color12') {
  const SymbolIcon = memo(function SymbolIcon({
    size = 24,
    color = defaultThemeColor,
    opacity,
    style,
    testID,
  }: IconProps & { testID?: string }) {
    const scheme = useShadowScheme()
    const themeId = useAppThemeId()
    const customTheme = useCustomTheme()
    const stripped = color.replace(/^\$/, '')
    const varMatch = VAR_TOKEN.exec(stripped)
    const token = varMatch ? varMatch[1]! : /^[A-Za-z][A-Za-z0-9]*$/.test(stripped) ? stripped : undefined
    const themeVars = token ? resolveThemeCssVars(themeId, scheme, customTheme) : undefined
    const palette: Record<string, string | undefined> = appThemes[scheme]
    const tintColor = token
      ? (themeVars?.[`--${token}`] ?? palette[token] ?? `var(--${token}, ${token})`)
      : color
    const styleOpacity = typeof style?.opacity === 'number' ? style.opacity : undefined
    const resolvedOpacity = opacity ?? styleOpacity
    const transform = typeof style?.transform === 'string' ? style.transform : undefined
    const imageStyle =
      resolvedOpacity !== undefined || transform !== undefined
        ? {
            ...(resolvedOpacity !== undefined ? { opacity: resolvedOpacity } : null),
            ...(transform !== undefined ? { transform } : null),
          }
        : undefined
    return (
      <macOS.Image
        systemName={systemName}
        size={size}
        tintColor={tintColor}
        style={imageStyle}
        testID={testID}
      />
    )
  })
  return Object.assign(SymbolIcon, { symbol: systemName })
}

import { type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { memo } from 'react'
import { useAppTheme } from '~/interface/platform/useAppTheme'
import type { IconProps } from './icon'

export function sfSymbolIcon(systemName: SFSymbolName, defaultThemeColor = 'color12') {
  const SymbolIcon = memo(function SymbolIcon({ size = 24, color = defaultThemeColor, opacity }: IconProps) {
    const theme: Record<string, string | undefined> = useAppTheme()
    const token = color.replace(/^\$/, '')
    return (
      <iOS.Image
        systemName={systemName}
        style={{ width: size, height: size, flexShrink: 0, opacity }}
        swiftStyle={{
          fontSize: size * 0.8,
          foregroundStyle: theme[token] ?? color,
          frameWithWidthAndHeightAndAlignment: { width: size, height: size, alignment: 'center' },
        }}
      />
    )
  })
  return Object.assign(SymbolIcon, { symbol: systemName })
}

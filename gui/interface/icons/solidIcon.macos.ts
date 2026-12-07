import type { SFSymbolName } from 'one'
import type { IconComponent } from './icon'
import { sfSymbolIcon } from './sfSymbolIcon'

export function nativeSolidIcon(symbol?: SFSymbolName, defaultThemeColor = 'color11'): IconComponent | undefined {
  return symbol ? (sfSymbolIcon(symbol, defaultThemeColor) as IconComponent) : undefined
}

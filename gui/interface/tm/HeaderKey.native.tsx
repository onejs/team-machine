import { style, useSystemScheme, type SFSymbolName, type StackScreenOptions } from 'one'
import { iOS as Swift } from 'one/ios'
import { Skinned } from 'one/skin'
import * as UI from 'one/ui'
import { Fragment, type ReactNode } from 'react'
import { row } from '~/interface/layout'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { RETRO_BAR_TEXT } from '~/interface/skins/skinTokens'
import type { BarSkin } from './mobile/next/ShellTabBar.native'

type HeaderItems = NonNullable<StackScreenOptions['unstable_headerRightItems']>
type HeaderItem = ReturnType<HeaderItems>[number]

type HeaderKeyProps = {
  skin: BarSkin
  symbol?: SFSymbolName
  // a key that reads, such as back to the timeline
  text?: string
  label: string
  prominent?: boolean
  disabled?: boolean
  onPress?: () => void
  // a key set among others in one channel rather than in its own
  grouped?: boolean
}

// a skin's own header key: the period's bordered button or the console's keycap. a native
// header item carrying it hides ios 26's shared glass.
export function HeaderKey(props: HeaderKeyProps) {
  return props.skin === 'hardware' ? <HardwareHeaderKey {...props} /> : <RetroHeaderKey {...props} />
}

function RetroHeaderKey({ symbol, text, label, prominent = false, disabled, onPress }: HeaderKeyProps) {
  const glyph = <Glyph symbol={symbol} text={text} ink={RETRO_BAR_TEXT} />
  // inside a native menu the menu takes the press
  if (!onPress) return <Skinned skin="retro.bar.button" {...key} aria-hidden>{glyph}</Skinned>
  return (
    <UI.Button {...key} skin={prominent ? 'retro.bar.compose' : 'retro.bar.button'} aria-label={label} disabled={disabled} style={disabled ? DISABLED : undefined} onClick={onPress}>
      {glyph}
    </UI.Button>
  )
}

// the console's keys stand recessed in its grey channel, alone or in a group
function HardwareHeaderKey({ symbol, text, label, prominent = false, disabled, onPress, grouped = false }: HeaderKeyProps) {
  const ink = useSystemScheme() === 'dark' ? '#e4e4e2' : '#2a2a2a'
  const cap = (
    <HardwareKeycap
      as={onPress ? 'button' : 'div'}
      variant={prominent ? 'send' : 'key'}
      ready={prominent}
      aria-label={onPress ? label : undefined}
      disabled={disabled}
      onClick={onPress}
      style={{ ...HARDWARE_KEY, ...(text ? { width: undefined, paddingInline: 10 } : null), ...(disabled ? DISABLED : null) }}
    >
      <Glyph symbol={symbol} text={text} ink={prominent ? '#ffffff' : ink} />
    </HardwareKeycap>
  )
  return grouped ? cap : <Skinned skin="composer.keywell">{cap}</Skinned>
}

function Glyph({ symbol, text, ink }: { symbol?: SFSymbolName; text?: string; ink: string }) {
  return (
    <>
      {symbol ? <Swift.Image systemName={symbol} style={SYMBOL} swiftStyle={{ ...SYMBOL_STYLE, foregroundStyle: ink }} /> : null}
      {text ? <span {...keyText} style={{ color: ink }}>{text}</span> : null}
    </>
  )
}

export function headerKeyItem(element: ReactNode): HeaderItem {
  return { type: 'custom', element, hidesSharedBackground: true }
}

// a page's native header buttons drawn as the skin's keys; the console sets them all in one channel
export function headerKeyItems(skin: BarSkin, items: HeaderItems): HeaderItems {
  if (skin === 'hardware') {
    return (props) => [headerKeyItem(
      <Skinned skin="composer.keywell">
        {items(props).map((item, index) => {
          if (item.type === 'button') {
            const symbol = item.icon?.type === 'sfSymbol' ? item.icon.name as SFSymbolName : undefined
            return <HeaderKey key={index} skin={skin} grouped symbol={symbol} text={symbol ? undefined : item.label} label={item.label ?? ''} disabled={item.disabled} onPress={item.onClick} />
          }
          return item.type === 'custom' ? <Fragment key={index}>{item.element}</Fragment> : null
        })}
      </Skinned>,
    )]
  }
  return (props) => items(props).map((item) => {
    if (item.type === 'button') {
      const symbol = item.icon?.type === 'sfSymbol' ? item.icon.name as SFSymbolName : undefined
      return headerKeyItem(
        <HeaderKey skin={skin} symbol={symbol} text={symbol ? undefined : item.label} label={item.label ?? ''} disabled={item.disabled} onPress={item.onClick} />,
      )
    }
    return item.type === 'custom' ? { ...item, hidesSharedBackground: true } : item
  })
}

// a pushed page's back key in place of the system's glass one
export function headerBackOptions(skin: BarSkin, onBack: () => void, text?: string) {
  return {
    headerBackVisible: false,
    unstable_headerLeftItems: () => [headerKeyItem(<HeaderKey skin={skin} symbol="chevron.left" text={text} label={text ?? 'Back'} onPress={onBack} />)],
  }
}

const DISABLED = { opacity: 0.45 }
const key = style(row, { minWidth: 38, height: 32, paddingInline: 8, alignItems: 'center', justifyContent: 'center' })
const HARDWARE_KEY = { width: 40, height: 32 } as const
const keyText = style({ fontSize: 13, lineHeight: '16px', fontWeight: '700', paddingRight: 2 })
const SYMBOL = { width: 22, height: 22 }
const SYMBOL_STYLE = {
  fontSize: 15,
  fontWeight: 'semibold',
  frameWithWidthAndHeightAndAlignment: { ...SYMBOL, alignment: 'center' },
} as const

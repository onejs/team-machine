import { style, useSystemScheme, type SFSymbolName } from 'one'
import { iOS as Swift } from 'one/ios'
import { Skinned } from 'one/skin'
import type { ReactNode } from 'react'
import { column, row } from '~/interface/layout'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { RETRO_TAB_ACTIVE, RETRO_TAB_IDLE } from '~/interface/skins/skinTokens'
import { TE_FONT_MECH, TE_SIGNAL } from '~/interface/skins/skinTokens'

// skins that trade the floating glass tab bar for a solid one of their own, edge to edge,
// shared by the shell's tabs and a conversation's dock
export type BarSkin = 'retro' | 'hardware'

export function barSkinOf(skinId: string): BarSkin | undefined {
  return skinId === 'retro' || skinId === 'hardware' ? skinId : undefined
}

export const TAB_ROW_HEIGHT: Record<BarSkin, number> = { retro: 49, hardware: 64 }

export function ShellTabBarFrame({ skin, bottom, zIndex, children }: {
  skin: BarSkin
  bottom: number
  zIndex: number
  children: ReactNode
}) {
  return (
    <Skinned skin={`${skin}.tabs`} data-testid="shell-tab-bar" style={{ ...FRAME[skin], zIndex, paddingBottom: bottom }}>
      {children}
    </Skinned>
  )
}

export function ShellTabButton(props: {
  skin: BarSkin
  label: string
  symbol: SFSymbolName | undefined
  badge?: string | number
  active: boolean
  onPress: () => void
}) {
  return props.skin === 'hardware' ? <HardwareTabKey {...props} /> : <RetroTabButton {...props} />
}

type TabButtonProps = Omit<Parameters<typeof ShellTabButton>[0], 'skin'>

// the hardware row's keys stand in one recessed channel cut into the strip, a gap between each,
// as a key grid on contrast.dev; the row draws it first, behind its keys
export function ShellTabWell({ skin }: { skin: BarSkin }) {
  return skin === 'hardware' ? <Skinned skin="hardware.keys.well" style={HW_WELL} /> : null
}

function RetroTabButton({ label, symbol, badge, active, onPress }: TabButtonProps) {
  const tint = active ? RETRO_TAB_ACTIVE : RETRO_TAB_IDLE
  return (
    <Skinned
      as="button"
      type="button"
      skin="retro.tabs.item"
      state={{ selected: active }}
      {...retroTabItem}
      role="tab"
      aria-label={badge ? `${label}, ${badge}` : label}
      aria-selected={active}
      onClick={onPress}
    >
      {symbol ? (
        <Swift.Image
          systemName={symbol}
          style={RETRO_TAB_SYMBOL}
          swiftStyle={{ fontSize: 21, foregroundStyle: tint, frameWithWidthAndHeightAndAlignment: { ...RETRO_TAB_SYMBOL, alignment: 'center' } }}
        />
      ) : null}
      <div {...tabLabelRow}>
        <span {...retroTabLabel} style={{ color: active ? '#ffffff' : RETRO_TAB_IDLE }}>{label}</span>
        {badge ? <span {...retroTabCount}>{badge}</span> : null}
      </div>
    </Skinned>
  )
}

// a latching key: the chosen tab stays pressed with its lamp lit
function HardwareTabKey({ label, symbol, badge, active, onPress }: TabButtonProps) {
  const ink = useSystemScheme() === 'dark' ? HW_INK.dark : HW_INK.light
  return (
    <div {...hwSlot}>
      <HardwareKeycap
        aria-label={badge ? `${label}, ${badge}` : label}
        externalPressed={active}
        onClick={onPress}
        style={HW_KEY}
      >
        {symbol ? (
          <Swift.Image
            systemName={symbol}
            style={HW_SYMBOL}
            swiftStyle={{ fontSize: 16, foregroundStyle: ink, frameWithWidthAndHeightAndAlignment: { ...HW_SYMBOL, alignment: 'center' } }}
          />
        ) : null}
      </HardwareKeycap>
      <div {...tabLabelRow}>
        <span {...hwLamp} style={active ? LAMP_ON : LAMP_OFF} />
        <span {...hwLabel} style={{ color: ink }}>{label.toLowerCase()}</span>
        {badge ? <span {...hwCount} style={{ color: ink }}>{badge}</span> : null}
      </div>
    </div>
  )
}

const HW_ROW_TOP = 9
const HW_KEY_HEIGHT = 34
const FRAME = {
  retro: { position: 'absolute', left: 0, right: 0, bottom: 0, colorScheme: 'dark' },
  hardware: { position: 'absolute', left: 0, right: 0, bottom: 0 },
} as const
export const shellTabRow = {
  retro: style(row, { height: TAB_ROW_HEIGHT.retro, alignItems: 'stretch', paddingInline: 2, paddingBlock: 2, gap: 2 }),
  hardware: style(row, { position: 'relative', height: TAB_ROW_HEIGHT.hardware, alignItems: 'stretch', paddingInline: 10, paddingTop: HW_ROW_TOP, gap: 4 }),
}
const tabLabelRow = style(row, { alignItems: 'center', gap: 3, maxWidth: '100%' })
const retroTabItem = style(column, { flex: 1, minWidth: 0, alignItems: 'center', justifyContent: 'center', gap: 1, borderWidth: 0, padding: 0 })
const RETRO_TAB_SYMBOL = { width: 30, height: 26 }
const retroTabLabel = style({ fontSize: 10, lineHeight: '12px', fontWeight: '700', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', minWidth: 0 })
const retroTabCount = style({ fontSize: 9, lineHeight: '12px', fontWeight: '700', color: '#ffffff', backgroundColor: '#c8323a', borderRadius: 6, paddingInline: 4, fontVariant: 'tabular-nums' })
const HW_INK = { light: '#2a2a2a', dark: '#e4e4e2' } as const
const hwSlot = style(column, { flex: 1, minWidth: 0, alignItems: 'center', gap: 9 })
const HW_KEY = { width: '100%', height: HW_KEY_HEIGHT } as const
const HW_WELL = { position: 'absolute', top: HW_ROW_TOP - 3, height: HW_KEY_HEIGHT + 6, left: 7, right: 7 } as const
const HW_SYMBOL = { width: 26, height: 22 }
const hwLamp = style({ width: 5, height: 5, borderRadius: 3 })
// a pilot light sunk in the panel, lit when its key is down
const LAMP_OFF = { backgroundColor: 'rgba(0,0,0,0.18)', boxShadow: 'inset 0 1px 1px rgba(0,0,0,0.35)' }
const LAMP_ON = { backgroundImage: `radial-gradient(circle at 45% 40%, #ffb19d, ${TE_SIGNAL} 55%, #b5240e)`, boxShadow: '0 0 4px rgba(236,91,43,0.6)' }
const hwLabel = style({ fontFamily: TE_FONT_MECH, fontSize: 9, lineHeight: '11px', letterSpacing: 0.3, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', minWidth: 0 })
const hwCount = style({ fontFamily: TE_FONT_MECH, fontSize: 9, lineHeight: '11px', fontVariant: 'tabular-nums' })

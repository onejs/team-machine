import { style } from 'one'
import { Skinned } from 'one/skin'
import * as UI from 'one/ui'
import type { ReactNode } from 'react'
import { ChevronDown, Plus } from '~/interface/icons/lucide'
import { row, singleLine } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { RETRO_BAR_TEXT } from '~/interface/skins/skinTokens'

export const RETRO_CONTROL_SIZE = 36
export const RETRO_NAV_CONTROL_SIZE = 44

export const retroBarRow = style(row, {
  minHeight: 48,
  flexShrink: 0,
  alignItems: 'center',
  paddingInline: 10,
  gap: 8,
})
export const retroBarButton = style(row, {
  minWidth: RETRO_CONTROL_SIZE,
  height: RETRO_CONTROL_SIZE,
  alignItems: 'center',
  justifyContent: 'center',
  paddingInline: 8,
  flexShrink: 0,
})
const title = style(singleLine, { lineHeight: '22px', minWidth: 0 })
const titleLine = style(row, { alignItems: 'center', justifyContent: 'center', gap: 4, minWidth: 0 })

const barBackground = <Skinned skin="retro.bar" style={{ ...overlayAbsoluteFill, pointerEvents: 'none' }} aria-hidden />

export function renderRetroBarBackground() {
  return barBackground
}

// a native header in the period's slate bar; pair it with useRetroNavigationAppearance so its glass draws dark
export const RETRO_HEADER_OPTIONS = {
  headerBackground: renderRetroBarBackground,
  headerTintColor: RETRO_BAR_TEXT,
  headerTitleStyle: { color: RETRO_BAR_TEXT },
  headerShadowVisible: false,
  statusBarStyle: 'light',
} as const

export function RetroBarTitle({ children, disclosure = false }: { children: ReactNode; disclosure?: boolean }) {
  return (
    <div {...titleLine}>
      <Skinned as="span" skin="retro.bar.title" {...title}>{children}</Skinned>
      {disclosure ? <ChevronDown size={11} color="#b8c7d8" /> : null}
    </div>
  )
}

export function RetroComposeButton({ onPress }: { onPress(): void }) {
  return (
    <UI.Button {...retroBarButton} skin="retro.bar.compose" aria-label="New chat" data-testid="retro-new-chat" onClick={onPress}>
      <Plus size={18} strokeWidth={2.5} color={RETRO_BAR_TEXT} />
    </UI.Button>
  )
}

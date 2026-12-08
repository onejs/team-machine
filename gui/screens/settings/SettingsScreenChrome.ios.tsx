import { Stack, style, systemColor, useRouter, useSafeAreaInsets, useSystemScheme, type StackScreenOptions } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { Skinned } from 'one/skin'
import { useMemo, type ReactNode } from 'react'
import { column, fill, quietScroll, scrollY } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { RETRO_SETTINGS_GROUND } from '~/interface/skins/skinTokens'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { RETRO_HEADER_OPTIONS } from '~/interface/tm/RetroTimelineChrome'
import { navigateBack } from '~/interface/tm/mobile/navBack'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import type { SettingsChromeProps, SettingsPaneProps } from './SettingsPresentationTypes'

export const isMacSettings = false
export const settingsGround = systemColor.systemGroupedBackground

const stage = style(column, fill, { position: 'relative' })
const scroll = style(scrollY, quietScroll, { backgroundColor: systemColor.systemGroupedBackground })
const content = style(column, { paddingInline: 16, gap: 'var(--c-space-5)' })

export function SettingsPane({ children }: SettingsPaneProps) {
  return children
}

// the system navigation bar carries the title, back and refresh, as the
// passwords screen's does. it stays opaque in the grouped ground: over a js
// scroll view the soft edge effect blurs the first header even at rest. the
// native stack takes only concrete colors, so the ground is spelled per scheme.
const GROUPED_GROUND = { light: '#F2F2F7', dark: '#000000' } as const
export function SettingsScreenChrome({ children, detailTitle, refresh, refreshing }: SettingsChromeProps) {
  usePipHidden(true)
  const router = useRouter()
  const scheme = useSystemScheme()
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  const skinGround = useAppSkinGround(scheme)
  const hardwareSkin = skinGround !== null
  const ground = isRetro
    ? RETRO_SETTINGS_GROUND[scheme === 'dark' ? 'dark' : 'light']
    : skinGround ?? GROUPED_GROUND[scheme === 'dark' ? 'dark' : 'light']
  const screenOptions = useMemo<StackScreenOptions>(() => ({
    headerShown: !isChrome,
    headerBackButtonDisplayMode: 'minimal',
    headerShadowVisible: false,
    hidesBottomBarWhenPushed: true,
    // the stack merges options, so dropping a key would leave the prior skin in place
    headerBackground: isRetro ? RETRO_HEADER_OPTIONS.headerBackground : undefined,
    headerTintColor: isRetro ? RETRO_HEADER_OPTIONS.headerTintColor : undefined,
    headerTitleStyle: isRetro ? RETRO_HEADER_OPTIONS.headerTitleStyle : undefined,
    statusBarStyle: isRetro ? RETRO_HEADER_OPTIONS.statusBarStyle : undefined,
    scrollEdgeEffects: isRetro ? { top: 'hidden', bottom: 'soft' } : undefined,
    headerStyle: isRetro ? undefined : { backgroundColor: ground },
    title: detailTitle ?? 'Settings',
    unstable_headerRightItems: refresh
      ? () => [
          {
            type: 'button',
            identifier: 'settings-refresh-connection-info',
            label: 'Refresh',
            'aria-label': 'Refresh connection info',
            icon: { type: 'sfSymbol', name: 'arrow.clockwise' },
            disabled: refreshing,
            onClick: refresh,
          },
        ]
      : () => [],
  }), [detailTitle, ground, isChrome, isRetro, refresh, refreshing])
  return (
    <>
      <Stack.Screen options={screenOptions} />
      <UI.SafeArea.Provider style={{ flex: 1, minHeight: 0 }}>
        <SettingsScroll
          ground={ground}
          hardwareSkin={hardwareSkin}
          isChrome={isChrome}
          isRetro={isRetro}
          title={detailTitle ?? 'Settings'}
          onBack={() => navigateBack(router)}
          refresh={refresh}
          refreshing={refreshing}
          scheme={scheme}
        >
          {children}
        </SettingsScroll>
      </UI.SafeArea.Provider>
    </>
  )
}

function SettingsScroll({
  children,
  ground,
  hardwareSkin,
  isChrome,
  isRetro,
  title,
  onBack,
  refresh,
  refreshing,
  scheme,
}: {
  children: ReactNode
  ground: string
  hardwareSkin: boolean
  isChrome: boolean
  isRetro: boolean
  title: string
  onBack: () => void
  refresh?: () => void
  refreshing?: boolean
  scheme: 'light' | 'dark' | null | undefined
}) {
  const insets = useSafeAreaInsets()
  const dark = scheme === 'dark'
  const iconColor = dark ? '#eef4ea' : '#141915'
  return (
    <div {...stage} style={hardwareSkin ? { backgroundColor: ground } : undefined}>
      {hardwareSkin ? (
        <Skinned
          skin={isRetro ? 'retro.settings.ground' : 'app.ground'}
          state={{ dark }}
          style={overlayAbsoluteFill}
        />
      ) : null}
      {isChrome ? (
        <div
          style={{
            position: 'relative',
            zIndex: 2,
            paddingTop: insets.top + 8,
            paddingLeft: 14,
            paddingRight: 14,
            paddingBottom: 6,
          }}
        >
          <ChromeDockShell
            style={{
              display: 'flex',
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingLeft: 10,
              paddingRight: 10,
              paddingTop: 7,
              paddingBottom: 7,
            }}
          >
            <HardwareKeycap
              type="button"
              aria-label="Back"
              onClick={onBack}
              style={{ width: 38, height: 32 }}
            >
              <iOS.Image
                systemName="chevron.left"
                swiftStyle={{ font: 'subheadline', fontWeight: 'semibold', foregroundColor: 'primary' }}
              />
            </HardwareKeycap>
            <div style={{ display: 'flex', flexDirection: 'row', alignItems: 'center', gap: 7 }}>
              <Skinned skin="overview.led" state={{ lit: true }} style={{ flexShrink: 0 }} />
              <span
                style={{
                  fontFamily: CHROME_FONT_UI,
                  fontSize: 16,
                  fontWeight: '700',
                  color: iconColor,
                  letterSpacing: 0.3,
                }}
              >
                {title}
              </span>
            </div>
            {refresh ? (
              <HardwareKeycap
                type="button"
                aria-label="Refresh connection info"
                disabled={refreshing}
                onClick={refresh}
                style={{ width: 38, height: 32 }}
              >
                <iOS.Image
                  systemName="arrow.clockwise"
                  swiftStyle={{ font: 'subheadline', fontWeight: 'semibold', foregroundColor: 'primary' }}
                />
              </HardwareKeycap>
            ) : (
              <div style={{ width: 38 }} />
            )}
          </ChromeDockShell>
        </div>
      ) : null}
      <div
        {...scroll}
        style={hardwareSkin ? { flex: 1, position: 'relative', zIndex: 1, backgroundColor: 'transparent' } : undefined}
      >
        <div {...content} style={{ paddingTop: 8, paddingBottom: insets.bottom + 40 }}>
          {children}
        </div>
      </div>
    </div>
  )
}

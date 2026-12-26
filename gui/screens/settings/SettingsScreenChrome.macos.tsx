import { style, systemColor, useRouter, useSafeAreaInsets, type Href, type SFSymbolName } from 'one'
import * as UI from 'one/ui'
import { macOS } from 'one/macos'
import { Skinned } from 'one/skin'
import { column, fill, quietScroll, row, scrollY, singleLine } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import { RETRO_BAR_TEXT, RETRO_SETTINGS_GROUND } from '~/interface/skins/skinTokens'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { useShadowScheme } from '~/interface/tm/style'
import { MacSplitContainer } from '@tm/mac-split'
import { SettingsIconBadge } from './SettingsScreenRows'
import type { SettingsChromeProps, SettingsPaneId } from './SettingsPresentationTypes'
import {
  setActiveSettingsPane,
  SettingsPane,
  SettingsPaneContext,
  useActiveSettingsPane,
} from './settingsPanes'

export { SettingsPane }
export const isMacSettings = true
// the window's own material shows through the settings pages
export const settingsGround = 'transparent'

type PaneDescriptor = {
  id: SettingsPaneId
  label: string
  systemName: SFSymbolName
  color: string
  group: 'Setup' | 'Workspace' | 'App'
}

const PANES: readonly PaneDescriptor[] = [
  { id: 'connection', label: 'Connection', systemName: 'network', color: '#30D158', group: 'Setup' },
  { id: 'models', label: 'Models', systemName: 'cpu.fill', color: '#5856D6', group: 'Setup' },
  { id: 'window', label: 'Window', systemName: 'macwindow', color: '#0A84FF', group: 'Workspace' },
  { id: 'chats', label: 'Chats', systemName: 'bubble.left.and.bubble.right.fill', color: '#5E5CE6', group: 'Workspace' },
  { id: 'shortcuts', label: 'Shortcuts', systemName: 'command', color: '#8E8E93', group: 'Workspace' },
  { id: 'voice', label: 'Voice', systemName: 'mic.fill', color: '#FF375F', group: 'App' },
  { id: 'appearance', label: 'Appearance', systemName: 'paintbrush.fill', color: '#0A84FF', group: 'App' },
  { id: 'about', label: 'About', systemName: 'info.circle', color: '#636366', group: 'App' },
]

const GROUPS: readonly PaneDescriptor['group'][] = ['Setup', 'Workspace', 'App']

const chrome = style(column, fill, { minHeight: 0, overflow: 'hidden' })
const sidebarWrap = style(column, fill, { minHeight: 0 })
const sidebarScroll = style(scrollY, quietScroll, fill, { minHeight: 0 })
const sidebarBody = style(column, { paddingInline: 10, paddingBottom: 16, gap: 2 })
const sidebarGroupTitle = style({
  fontSize: 11,
  lineHeight: '15px',
  fontWeight: '600',
  color: systemColor.secondaryLabel,
  paddingLeft: 10,
  paddingTop: 12,
  paddingBottom: 4,
})
const sidebarItem = style(row, {
  alignItems: 'center',
  gap: 9,
  height: 32,
  paddingInline: 8,
  borderRadius: 8,
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
    active: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.1))',
  },
})
const sidebarItemSelected = style(sidebarItem, {
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.13))',
})
const sidebarLabel = style(singleLine, {
  fontSize: 13,
  lineHeight: '17px',
  fontWeight: '500',
  color: systemColor.label,
})
const sidebarLabelSelected = style(sidebarLabel, {})

const detailPane = style(column, fill, { minHeight: 0, backgroundColor: 'transparent' })
const detailScroll = style(scrollY, quietScroll, fill, { minHeight: 0 })
const detailContent = style(column, {
  width: '100%',
  maxWidth: 560,
  paddingInline: 24,
  paddingBottom: 28,
  gap: 18,
})
const detailHeader = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 10,
  minHeight: 30,
})
const detailHeading = style(row, { alignItems: 'center', gap: 8, minWidth: 0 })
const detailTitleText = style(singleLine, {
  fontSize: 16,
  lineHeight: '21px',
  fontWeight: '700',
  color: systemColor.label,
})
export function SettingsScreenChrome({ children, detailTitle, parent, refresh, refreshing }: SettingsChromeProps) {
  const router = useRouter()
  const topInset = useSafeAreaInsets().top
  const selected = useActiveSettingsPane()
  const scheme = useShadowScheme()
  const dark = scheme === 'dark'
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  const appGround = useAppSkinGround(scheme)
  const skinGround = isRetro ? RETRO_SETTINGS_GROUND[scheme] : appGround
  const skinned = skinGround !== null
  const chromeUiFont = isChrome ? { fontFamily: CHROME_FONT_UI } : undefined
  const retroSelectedStyle = isRetro
    ? {
        backgroundImage: 'linear-gradient(180deg, #5ba5e5 0%, #237ac4 50%, #1a63a8 100%)',
        boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.28)',
      }
    : undefined
  const currentDescriptor = PANES.find((entry) => entry.id === selected) ?? PANES[0]!
  const returnToSettings = () => {
    if (router.canGoBack()) router.back()
    else router.replace('/settings' as Href)
  }

  const sidebar = (
    <div {...sidebarWrap} style={skinned ? { position: 'relative', backgroundColor: skinGround } : undefined}>
      {skinned ? (
        <Skinned skin={isRetro ? 'retro.settings.ground' : 'app.ground'} state={{ dark }} style={overlayAbsoluteFill} />
      ) : null}
      <div {...sidebarScroll} style={skinned ? { position: 'relative', zIndex: 1 } : undefined}>
        <div {...sidebarBody} style={{ paddingTop: Math.max(44, topInset) }}>
          {GROUPS.map((group, groupIndex) => {
            const entries = PANES.filter((entry) => entry.group === group)
            return (
              <div key={group} {...column} style={{ gap: 2 }}>
                {groupIndex > 0 ? <span {...sidebarGroupTitle} style={chromeUiFont}>{group}</span> : null}
                {entries.map((entry) => {
                  const isSelected = detailTitle ? parent === entry.id : selected === entry.id
                  return (
                    <UI.Button
                      key={entry.id}
                      {...(isSelected ? sidebarItemSelected : sidebarItem)}
                      style={isSelected ? retroSelectedStyle : undefined}
                      aria-label={entry.label}
                      aria-pressed={isSelected}
                      onClick={() => {
                        setActiveSettingsPane(entry.id)
                        if (detailTitle) returnToSettings()
                      }}
                    >
                      <SettingsIconBadge systemName={entry.systemName} color={entry.color} />
                      <span
                        {...(isSelected ? sidebarLabelSelected : sidebarLabel)}
                        style={isSelected && isRetro ? { color: RETRO_BAR_TEXT } : chromeUiFont}
                      >
                        {entry.label}
                      </span>
                    </UI.Button>
                  )
                })}
              </div>
            )
          })}
        </div>
      </div>
    </div>
  )

  const content = (
    <div {...detailPane}>
      <div key={detailTitle ?? selected} {...detailScroll}>
        <div {...detailContent} style={{ paddingTop: Math.max(44, topInset + 12) }}>
          <div {...detailHeader}>
            <div {...detailHeading}>
              {!detailTitle ? (
                <SettingsIconBadge systemName={currentDescriptor.systemName} color={currentDescriptor.color} />
              ) : null}
              <span {...detailTitleText} style={chromeUiFont}>{detailTitle ?? currentDescriptor.label}</span>
            </div>
            {detailTitle ? (
              <macOS.Button
                title="Back"
                systemImage="chevron.left"
                onPress={returnToSettings}
                style={{ width: 72, height: 24 }}
              />
            ) : refresh && selected === 'connection' ? (
              <macOS.Button
                title="Refresh Routes"
                testID="settings-refresh-connection-info"
                disabled={refreshing}
                onPress={refresh}
                style={{ width: 118, height: 24 }}
              />
            ) : null}
          </div>
          <SettingsPaneContext.Provider value={selected}>{children}</SettingsPaneContext.Provider>
        </div>
      </div>
    </div>
  )

  return (
    <div {...chrome} style={skinned ? { position: 'relative', backgroundColor: skinGround } : undefined}>
      {skinned ? (
        <Skinned skin={isRetro ? 'retro.settings.ground' : 'app.ground'} state={{ dark }} style={overlayAbsoluteFill} />
      ) : null}
      <div style={skinned ? { flex: 1, minHeight: 0, display: 'flex', position: 'relative', zIndex: 1 } : { flex: 1, minHeight: 0, display: 'flex' }}>
        <MacSplitContainer
          sidebarWidth={216}
          minSidebarWidth={184}
          maxSidebarWidth={260}
          sidebar={sidebar}
          content={content}
          onEvent={() => {}}
        />
      </div>
    </div>
  )
}

import { useContext, useEffect } from 'react'
import { style, useRouter, useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { IS_LINUX, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { Skinned } from 'one/skin'
import { ChevronLeft, Cpu, Globe, Info, MessageCircle, Mic, RefreshCw, Sparkles } from '~/interface/icons/lucide'
import { column, fill, quietScroll, row, scrollY, singleLine, textSize } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import { RETRO_BAR_TEXT, RETRO_SETTINGS_GROUND } from '~/interface/skins/skinTokens'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { RetroBarTitle, retroBarButton, retroBarRow } from '~/interface/tm/RetroTimelineChrome'
import { useShadowScheme } from '~/interface/tm/style'
import { GlassIconButton } from '~/interface/tm/GlassIconButton'
import { ActionButton } from '~/interface/tm/shellParts'
import { useWorkspaceWide } from '~/interface/tm/useWorkspaceWindow'
import { navigateBack } from '~/interface/tm/mobile/navBack'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import type { SettingsChromeProps, SettingsPaneId } from './SettingsPresentationTypes'
import {
  setActiveSettingsPane,
  SettingsInDialog,
  SettingsPane,
  SettingsPaneContext,
  useActiveSettingsPane,
} from './settingsPanes'

export { SettingsPane }
export const isMacSettings = false

type WebPaneDescriptor = {
  id: SettingsPaneId
  label: string
  color: string
  Icon: typeof Globe
}

const WEB_PANES: readonly WebPaneDescriptor[] = [
  { id: 'connection', label: 'Connection', color: '#30D158', Icon: Globe },
  { id: 'models', label: 'Models', color: '#5856D6', Icon: Cpu },
  { id: 'chats', label: 'Chats', color: '#5E5CE6', Icon: MessageCircle },
  { id: 'voice', label: 'Voice', color: '#FF375F', Icon: Mic },
  { id: 'appearance', label: 'Appearance', color: '#0A84FF', Icon: Sparkles },
  { id: 'about', label: 'About', color: '#636366', Icon: Info },
]

const scroll = style(scrollY, quietScroll)
const content = style(column, {
  width: '100%',
  maxWidth: 720,
  alignSelf: 'center',
  paddingInline: 'var(--c-space-4)',
  gap: 'var(--c-space-5)',
})
const header = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  paddingTop: 'var(--c-space-1)',
})
const title = style(textSize[9], { fontWeight: '800', color: 'var(--color12)' })
const actions = style(row, { marginLeft: 'auto' })

// a grouped ground, so the compact rows' cards read in light mode as they do over the mac window
export const settingsGround = 'light-dark(var(--color2), var(--color1))'
const desktopShell = style(row, fill, {
  height: '100%',
  minHeight: 0,
  overflow: 'hidden',
  backgroundColor: settingsGround,
})
const desktopSidebar = style(column, {
  width: 244,
  flexShrink: 0,
  minHeight: 0,
  backgroundColor: 'light-dark(#f3f3f5, #111215)',
})
const desktopSidebarTop = style(row, {
  height: 54,
  alignItems: 'center',
  gap: 8,
  paddingInline: 12,
})
const desktopBackButton = style(row, {
  alignItems: 'center',
  gap: 4,
  height: 28,
  paddingInline: 8,
  borderRadius: 7,
  color: 'var(--color11)',
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))',
    active: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.11))',
  },
})
const desktopBackLabel = style({ fontSize: 13, fontWeight: '500', color: 'var(--color11)' })
const desktopSidebarTitle = style({ paddingInline: 8, fontSize: 15, fontWeight: '600', color: 'var(--color12)' })
const desktopSidebarList = style(column, {
  padding: '12px 10px',
  gap: 2,
})
const desktopNavItem = style(row, {
  alignItems: 'center',
  gap: 10,
  height: 34,
  paddingInline: 8,
  borderRadius: 8,
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
    active: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.1))',
  },
})
const desktopNavItemSelected = style(desktopNavItem, {
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.075), rgba(255, 255, 255, 0.11))',
})
const desktopIconBadge = style(row, {
  width: 22,
  height: 22,
  borderRadius: 6,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
})
const desktopNavLabel = style(singleLine, {
  fontSize: 13.5,
  fontWeight: '500',
  color: 'var(--color11)',
})
const desktopNavLabelSelected = style(desktopNavLabel, {
  color: 'var(--color12)',
})
const desktopDetailScroll = style(scrollY, quietScroll, fill, {
  minWidth: 0,
  minHeight: 0,
})
const desktopDetailContent = style(column, {
  width: '100%',
  maxWidth: 640,
  padding: '28px 32px 48px',
  gap: 22,
})
const desktopDetailHeader = style(row, {
  alignItems: 'center',
  gap: 10,
  minHeight: 34,
})
const desktopDetailTitle = style({
  fontSize: 22,
  lineHeight: '28px',
  fontWeight: '700',
  letterSpacing: -0.3,
  color: 'var(--color12)',
})

export function SettingsScreenChrome({
  children,
  detailTitle,
  parent,
  refresh,
  refreshing,
}: SettingsChromeProps) {
  usePipHidden(true)
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const wide = useWorkspaceWide(760)
  const activePane = useActiveSettingsPane()
  const dialog = useContext(SettingsInDialog)
  const inDialog = dialog !== null
  // a dialog's page goes back to its first page; its first page closes by the dialog's own close
  const back = dialog ? (detailTitle ? () => dialog.open(parent) : undefined) : () => navigateBack(router)
  const openFirstPage = () => {
    if (dialog) dialog.open()
    else router.replace('/settings')
  }
  const openParent = () => {
    if (parent) setActiveSettingsPane(parent)
    openFirstPage()
  }
  const isDesktopWeb = IS_NON_MAC_DESKTOP && wide
  useEffect(() => {
    if (!isDesktopWeb || inDialog || IS_LINUX || typeof window === 'undefined') return
    const onKeyDown = (raw: Event) => {
      const event = raw as unknown as KeyboardEvent
      if (event.defaultPrevented || event.key !== 'Escape' || event.metaKey || event.ctrlKey || event.altKey) return
      const target = event.target instanceof HTMLElement ? event.target : null
      if (target?.matches('input, textarea, select, [contenteditable="true"]')) {
        target.blur()
        return
      }
      if (document.querySelector('[role="dialog"], [role="menu"]:popover-open, .tm-menu:popover-open, [data-testid$="-popover"]:popover-open, dialog[open]')) return
      event.preventDefault()
      navigateBack(router)
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [inDialog, isDesktopWeb, router])
  const scheme = useShadowScheme()
  const dark = scheme === 'dark'
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  const appGround = useAppSkinGround(scheme)
  const skinGround = isRetro ? RETRO_SETTINGS_GROUND[scheme] : appGround
  const skinned = skinGround !== null
  const chromeUiFont = isChrome ? { fontFamily: CHROME_FONT_UI } : undefined
  const retroSelectedNavStyle = isRetro
    ? {
        backgroundImage: 'linear-gradient(180deg, #5ba5e5 0%, #237ac4 50%, #1a63a8 100%)',
        boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.28)',
      }
    : undefined

  if (isDesktopWeb) {
    const current = WEB_PANES.find((pane) => pane.id === activePane) ?? WEB_PANES[0]
    const CurrentIcon = current.Icon
    return (
      <SettingsPaneContext.Provider value={detailTitle ? null : activePane}>
        <div
          {...desktopShell}
          style={skinned ? { position: 'relative', backgroundColor: skinGround } : undefined}
        >
          {skinned ? (
            <Skinned
              skin={isRetro ? 'retro.settings.ground' : 'app.ground'}
              state={{ dark }}
              style={overlayAbsoluteFill}
            />
          ) : null}
          <div
            {...desktopSidebar}
            style={
              isRetro
                ? {
                    position: 'relative',
                    zIndex: 1,
                    backgroundColor: dark ? 'rgba(22, 29, 38, 0.72)' : 'rgba(232, 237, 243, 0.78)',
                    borderColor: dark ? '#141b23' : '#a8b1bc',
                  }
                : skinned
                  ? { position: 'relative', zIndex: 1, backgroundColor: 'transparent' }
                  : undefined
            }
          >
            {isRetro ? (
              <Skinned skin="retro.bar" style={{ height: 54, display: 'flex', alignItems: 'center', paddingInline: 12 }}>
                {IS_LINUX || inDialog ? (
                  <RetroBarTitle>Settings</RetroBarTitle>
                ) : (
                  <UI.Button
                    {...retroBarButton}
                    skin="retro.bar.button"
                    aria-label="Back to workspace"
                    onClick={() => navigateBack(router)}
                    style={{ height: 30, gap: 4, paddingInline: 9 }}
                  >
                    <ChevronLeft size={14} color={RETRO_BAR_TEXT} />
                    <span style={{ fontSize: 12.5, fontWeight: '700', color: RETRO_BAR_TEXT }}>Workspace</span>
                  </UI.Button>
                )}
              </Skinned>
            ) : (
              <div {...desktopSidebarTop}>
                {/* linux settings is its own window, closed by its title bar */}
                {inDialog ? (
                  <span {...desktopSidebarTitle} style={chromeUiFont}>Settings</span>
                ) : IS_LINUX ? null : (
                  <UI.Button
                    {...desktopBackButton}
                    aria-label="Back to workspace"
                    onClick={() => navigateBack(router)}
                  >
                    <ChevronLeft size={16} color="color11" />
                    <span {...desktopBackLabel} style={chromeUiFont}>Workspace</span>
                  </UI.Button>
                )}
              </div>
            )}
            <div
              {...desktopSidebarList}
              role="tablist"
              aria-label="Settings sections"
              aria-orientation="vertical"
            >
              {WEB_PANES.map((pane, index) => {
                const selected = detailTitle ? parent === pane.id : activePane === pane.id
                const Icon = pane.Icon
                return (
                  <UI.Button
                    key={pane.id}
                    {...(selected ? desktopNavItemSelected : desktopNavItem)}
                    style={selected ? retroSelectedNavStyle : undefined}
                    role="tab"
                    id={`web-settings-tab-${pane.id}`}
                    tabIndex={selected || (detailTitle && index === 0) ? 0 : -1}
                    aria-label={pane.label}
                    aria-selected={selected}
                    aria-controls="web-settings-panel"
                    data-testid={`web-settings-pane-${pane.id}`}
                    onKeyDown={(event) => {
                      let nextIndex = -1
                      if (event.key === 'ArrowDown') nextIndex = (index + 1) % WEB_PANES.length
                      else if (event.key === 'ArrowUp') nextIndex = (index - 1 + WEB_PANES.length) % WEB_PANES.length
                      else if (event.key === 'Home') nextIndex = 0
                      else if (event.key === 'End') nextIndex = WEB_PANES.length - 1
                      if (nextIndex < 0) return
                      event.preventDefault()
                      const nextPane = WEB_PANES[nextIndex]!
                      setActiveSettingsPane(nextPane.id)
                      if (detailTitle) openFirstPage()
                      const target = document.getElementById(`web-settings-tab-${nextPane.id}`)
                      target?.focus()
                    }}
                    onClick={() => {
                      setActiveSettingsPane(pane.id)
                      if (detailTitle) openFirstPage()
                    }}
                  >
                    <div {...desktopIconBadge} style={{ backgroundColor: pane.color }}>
                      <Icon size={13} color="white" />
                    </div>
                    <span
                      {...(selected ? desktopNavLabelSelected : desktopNavLabel)}
                      style={selected && isRetro ? { color: RETRO_BAR_TEXT } : chromeUiFont}
                    >
                      {pane.label}
                    </span>
                  </UI.Button>
                )
              })}
            </div>
          </div>

          <div
            {...desktopDetailScroll}
            style={skinned ? { position: 'relative', zIndex: 1, backgroundColor: 'transparent' } : undefined}
            id="web-settings-panel"
            role="tabpanel"
            aria-labelledby={`web-settings-tab-${current.id}`}
          >
            <div {...desktopDetailContent}>
              <div {...desktopDetailHeader}>
                {parent ? (
                  <UI.Button {...desktopBackButton} aria-label="Back" onClick={openParent}>
                    <ChevronLeft size={18} color="color11" />
                  </UI.Button>
                ) : null}
                {!detailTitle ? (
                  <div {...desktopIconBadge} style={{ backgroundColor: current.color, width: 26, height: 26, borderRadius: 7 }}>
                    <CurrentIcon size={15} color="white" />
                  </div>
                ) : null}
                <span {...desktopDetailTitle} style={chromeUiFont}>{detailTitle ?? current.label}</span>
                {refresh ? (
                  <div {...actions}>
                    <ActionButton label="Refresh Routes" testID="settings-refresh-connection-info" disabled={refreshing} onPress={refresh} />
                  </div>
                ) : null}
              </div>
              {children}
            </div>
          </div>
        </div>
      </SettingsPaneContext.Provider>
    )
  }

  return (
    <div
      {...(isRetro ? column : scroll)}
      style={
        isRetro
          ? { flex: 1, minHeight: 0, position: 'relative', backgroundColor: skinGround ?? undefined }
          : skinned
            ? { position: 'relative', backgroundColor: skinGround }
            : undefined
      }
    >
      {skinned ? (
        <Skinned
          skin={isRetro ? 'retro.settings.ground' : 'app.ground'}
          state={{ dark }}
          style={overlayAbsoluteFill}
        />
      ) : null}
      {isRetro ? (
        <Skinned skin="retro.bar" style={{ position: 'relative', zIndex: 2, paddingTop: insets.top }}>
          <div {...retroBarRow} style={{ position: 'relative', justifyContent: 'space-between' }}>
            <UI.Button
              {...retroBarButton}
              skin="retro.bar.button"
              aria-label="Back"
              onClick={back ?? (() => dialog?.close())}
              style={{ position: 'relative', zIndex: 1, gap: 4, paddingInline: 10 }}
            >
              <ChevronLeft size={15} color={RETRO_BAR_TEXT} />
              <span style={{ color: RETRO_BAR_TEXT, fontSize: 13, fontWeight: '700' }}>Back</span>
            </UI.Button>
            <div
              style={{
                position: 'absolute',
                left: 84,
                right: 84,
                top: 0,
                bottom: 0,
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'center',
                pointerEvents: 'none',
              }}
            >
              <RetroBarTitle>{detailTitle ?? 'Settings'}</RetroBarTitle>
            </div>
            {refresh ? (
              <UI.Button
                {...retroBarButton}
                skin="retro.bar.button"
                aria-label="Refresh connection info"
                disabled={refreshing}
                onClick={refresh}
                style={{ position: 'relative', zIndex: 1 }}
              >
                <RefreshCw size={15} color={RETRO_BAR_TEXT} opacity={refreshing ? 0.45 : 1} />
              </UI.Button>
            ) : (
              <div style={{ width: 36 }} />
            )}
          </div>
        </Skinned>
      ) : null}
      <div
        {...(isRetro ? scroll : column)}
        style={isRetro ? { flex: 1, minHeight: 0, position: 'relative', zIndex: 1 } : { position: 'relative', zIndex: 1 }}
      >
        <div
          {...content}
          style={{
            paddingTop: isRetro ? 16 : insets.top + 6,
            paddingBottom: insets.bottom + 40,
          }}
        >
          {isRetro ? null : (
            <div {...header} style={inDialog ? { paddingRight: 40 } : undefined}>
              {back ? (
                <GlassIconButton label="Back" onPress={back} size={38}>
                  <ChevronLeft size={20} color="color11" />
                </GlassIconButton>
              ) : null}
              <span {...title} style={chromeUiFont}>{detailTitle ?? 'Settings'}</span>
              {refresh ? (
                <div {...actions}>
                  <GlassIconButton
                    testID="settings-refresh-connection-info"
                    label="Refresh connection info"
                    hint="Refresh LAN, tailnet, and tunnel routes, and check enrolled cloud credentials when direct is reachable"
                    onPress={refresh}
                    size={38}
                  >
                    <RefreshCw size={18} color="color11" opacity={refreshing ? 0.45 : 1} />
                  </GlassIconButton>
                </div>
              ) : null}
            </div>
          )}
          {children}
        </div>
      </div>
    </div>
  )
}

import { createElement, useLayoutEffect, useRef } from 'react'
import { style, useReducedMotion, useRouter } from 'one'
import * as UI from 'one/ui'
import { Skinned } from 'one/skin'
import { useFeed } from '~/features/tm/feed/useFeed'
import { useFeedCleared } from '~/features/tm/feed/cleared'
import { Settings } from '~/interface/icons/lucide'
import { Glass } from '~/ui/Glass'
import { ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { CHROME_ACID } from '~/interface/skins/skinTokens'
import { RETRO_BAR_TEXT, RETRO_TAB_ACTIVE, RETRO_TAB_IDLE } from '~/interface/skins/skinTokens'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { column, compactOnly, fill, row } from '~/interface/layout'
import { feedNeedsYou } from '../feedPip'
import { useShownSection, workspaceSections, type ShellTab } from './sections'
import type { Animatable } from './sidebarGlide'

const sectionStripWrap = style(column, {
  position: 'relative',
  flexShrink: 0,
  paddingInline: 12,
  paddingBottom: 10,
})

const sectionStripTrack = style(row, {
  position: 'relative',
  height: 34,
  borderRadius: 999,
  padding: 3,
  gap: 2,
  alignItems: 'center',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.06))',
})

const sectionStripButton = style(row, fill, {
  position: 'relative',
  height: 26,
  minWidth: 0,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))',
    active: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.11))',
  },
})

// the chosen section sits on the pill, which glides beneath the buttons
const activeSectionStripButton = style(sectionStripButton, { backgroundColor: 'transparent' })

const SECTION_COUNT = workspaceSections.length
const sectionPill = style({
  position: 'absolute',
  top: 4,
  left: 3,
  height: 26,
  width: `calc((100% - ${6 + 2 * (SECTION_COUNT - 1)}px) / ${SECTION_COUNT})`,
  borderRadius: 999,
  backgroundColor: 'light-dark(#ffffff, rgba(255, 255, 255, 0.16))',
  boxShadow: '0 1px 2px rgba(0, 0, 0, 0.08)',
  pointerEvents: 'none',
})

// every section's sidebar draws its own strip; they share the pill's travel, so the
// strip a switch reveals carries the glide on from where the last one left it
const PILL_GLIDE_MS = 220
let pillGlide: { from: number; to: number; start: number } | null = null
const pillAt = (now: number) => {
  if (!pillGlide) return null
  const t = Math.min(1, (now - pillGlide.start) / PILL_GLIDE_MS)
  return pillGlide.from + (pillGlide.to - pillGlide.from) * (1 - (1 - t) ** 3)
}
const pillTransform = (index: number) => `translateX(calc(${index} * (100% + 2px)))`

function SectionPill({ index }: { index: number }) {
  const ref = useRef<HTMLDivElement>(null)
  const reducedMotion = useReducedMotion()
  useLayoutEffect(() => {
    const now = performance.now()
    const from = pillAt(now) ?? index
    pillGlide = { from, to: index, start: now }
    if (reducedMotion || Math.abs(from - index) < 0.01 || !ref.current) return
    const glide = (ref.current as Animatable).animate(
      [{ transform: pillTransform(from) }, { transform: pillTransform(index) }],
      { duration: PILL_GLIDE_MS, easing: 'cubic-bezier(0.33, 1, 0.68, 1)' },
    )
    return () => glide.cancel()
  }, [index, reducedMotion])
  return <div ref={ref} {...sectionPill} style={{ transform: pillTransform(index) }} />
}

const sectionStripDot = style(column, {
  position: 'absolute',
  top: 5,
  right: 12,
  width: 5,
  height: 5,
  borderRadius: 3,
  backgroundColor: 'var(--orange10)',
  pointerEvents: 'none',
})

// the phone's floating tab bar, drawn by the app on the web where One draws plain
// text tabs: icons on glass with the selected tab in a soft capsule, shown only
// in a compact window, where the bar replaces the sidebar's section strip
export function WebTabBar({ tab: routeTab, onSelect }: { tab: ShellTab; onSelect(tab: ShellTab): void }) {
  const tab = useShownSection(routeTab)
  const { entries } = useFeed()
  const cleared = useFeedCleared()
  const feedBadge = feedNeedsYou(entries, cleared).length
  const router = useRouter()
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const retro = skinId === 'retro'
  // retro and hardware sit their tabs on a solid strip, edge to edge, as on the iPhone
  const solidBar = retro || skinId === 'hardware'
  const badgeOf = (id: ShellTab) => (id === 'feed' && feedBadge > 0 ? tabBadge(feedBadge) : '')
  const items = (
    <>
      {workspaceSections.map(({ id, label, icon: Icon }) => {
        const active = tab === id
        const badge = badgeOf(id)
        return (
          <UI.Button
            key={id}
            {...(active ? activeWebTab : webTab)}
            style={retro ? (active ? RETRO_WEB_TAB_ACTIVE : RETRO_WEB_TAB) : isChrome && active ? { backgroundColor: 'rgba(138, 230, 46, 0.24)' } : undefined}
            role="tab"
            aria-label={label}
            aria-selected={active}
            data-testid={`web-tab-${id}`}
            onClick={() => onSelect(id)}
          >
            <Icon size={retro ? 22 : 26} color={retro ? (active ? RETRO_TAB_ACTIVE : RETRO_TAB_IDLE) : active ? (isChrome ? CHROME_ACID : 'var(--blue10)') : 'color12'} strokeWidth={1.75} />
            {retro ? <span {...retroWebTabLabel} style={{ color: active ? '#ffffff' : RETRO_TAB_IDLE }}>{label}</span> : null}
            {badge ? <span {...webTabBadge}>{badge}</span> : null}
          </UI.Button>
        )
      })}
      {/* the phone keeps settings in its logo menu; until the web header has that menu, the bar holds it */}
      <UI.Button {...webTab} style={retro ? RETRO_WEB_TAB : undefined} aria-label="Settings" onClick={() => void router.push('/settings')}>
        <Settings size={retro ? 22 : 26} color={retro ? RETRO_TAB_IDLE : 'color12'} strokeWidth={1.75} />
        {retro ? <span {...retroWebTabLabel} style={{ color: RETRO_TAB_IDLE }}>Settings</span> : null}
      </UI.Button>
    </>
  )
  return (
    <div {...webTabBarFrame} role="tablist" aria-label="Workspace sections" style={solidBar ? { left: 0, right: 0, bottom: 0 } : undefined}>
      {solidBar ? <Skinned skin={`${skinId}.tabs`} style={webTabBarGlass}>{items}</Skinned> : isChrome ? (
        <ChromeDockShell style={{ ...webTabBarGlass, padding: 6 }}>{items}</ChromeDockShell>
      ) : (
        <Glass radius={999} style={webTabBarGlass}>{items}</Glass>
      )}
    </div>
  )
}

function tabBadge(badge: unknown) {
  return typeof badge === 'number' ? (badge > 99 ? '99+' : String(badge)) : typeof badge === 'string' ? badge : ''
}

const webTabBarFrame = style(column, compactOnly, {
  position: 'fixed',
  left: 20,
  right: 20,
  bottom: 'max(12px, env(safe-area-inset-bottom))',
  zIndex: 10,
})
// the period's tab: a lit square behind the chosen glyph and its label, as on the iPhone
const RETRO_WEB_TAB = { borderRadius: 4, backgroundColor: 'transparent', gap: 1 } as const
const RETRO_WEB_TAB_ACTIVE = { ...RETRO_WEB_TAB, backgroundColor: 'rgba(255,255,255,0.13)', boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.10)' } as const
const retroWebTabLabel = style({ fontSize: 10, lineHeight: '12px', fontWeight: '700' })
const webTabBarGlass = {
  display: 'flex',
  flexDirection: 'row',
  height: 62,
  padding: 4,
  alignItems: 'stretch',
  boxShadow: '0 8px 30px rgba(0, 0, 0, 0.12)',
} as const
const webTab = style(column, fill, {
  position: 'relative',
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 999,
  backgroundColor: { default: 'transparent', active: 'light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.1))' },
})
const activeWebTab = style(webTab, {
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.07), rgba(255, 255, 255, 0.12))',
})
const webTabBadge = style({
  position: 'absolute',
  top: 6,
  left: '55%',
  minWidth: 18,
  height: 18,
  paddingInline: 5,
  borderRadius: 9,
  backgroundColor: 'var(--red10)',
  color: 'white',
  fontSize: 11,
  fontWeight: '600',
  lineHeight: '18px',
  textAlign: 'center',
  fontVariantNumeric: 'tabular-nums',
})

export function SectionStrip({ tab: routeTab, compact = false, onSelect }: {
  tab: ShellTab
  compact?: boolean
  onSelect(tab: ShellTab): void
}) {
  const tab = useShownSection(routeTab)
  const { entries } = useFeed()
  const cleared = useFeedCleared()
  const needsYouCount = feedNeedsYou(entries, cleared).length
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const retro = skinId === 'retro'
  const buttons = workspaceSections.map(({ id: entry, label, icon: Icon }, index) => {
    const active = tab === entry
    const iconColor = retro ? (active ? '#8bccff' : RETRO_BAR_TEXT) : active ? (isChrome ? CHROME_ACID : 'color12') : 'color10'
    return (
      <UI.Button
        key={entry}
        {...(active ? activeSectionStripButton : sectionStripButton)}
        style={
          retro ? { borderRadius: 4, backgroundColor: active ? '#3e576e' : 'transparent' } : isChrome && active
            ? {
                backgroundColor: 'rgba(138, 230, 46, 0.22)',
                boxShadow: 'inset 0 0 0 1px rgba(138, 230, 46, 0.55)',
              }
            : undefined
        }
        nativeButton={false}
        render={createElement('div', { title: label })}
        role="tab"
        tabIndex={active ? 0 : -1}
        aria-label={label}
        aria-selected={active}
        data-testid={`shell-tab-${entry}`}
        onKeyDown={(event) => {
          let nextIndex = -1
          if (event.key === 'ArrowRight') nextIndex = (index + 1) % workspaceSections.length
          else if (event.key === 'ArrowLeft') nextIndex = (index - 1 + workspaceSections.length) % workspaceSections.length
          else if (event.key === 'Home') nextIndex = 0
          else if (event.key === 'End') nextIndex = workspaceSections.length - 1
          if (nextIndex < 0) return
          event.preventDefault()
          const next = workspaceSections[nextIndex]!
          onSelect(next.id)
          const container = event.currentTarget.parentElement
          const target = container?.querySelector(`[data-testid="shell-tab-${next.id}"]`) as HTMLElement | null
          target?.focus?.()
        }}
        onClick={() => onSelect(entry)}
      >
        <Icon size={15} color={iconColor} />
        {entry === 'feed' && !active && needsYouCount > 0 ? <div {...sectionStripDot} /> : null}
      </UI.Button>
    )
  })
  return (
    <div {...sectionStripWrap} style={compact ? { width: 224, padding: 0 } : undefined}>
      {isChrome ? (
        <ChromeDockShell
          style={{
            display: 'flex',
            flexDirection: 'row',
            height: 36,
            padding: 4,
            gap: 2,
            alignItems: 'center',
          }}
        >
          {buttons}
        </ChromeDockShell>
      ) : (
        <Skinned skin="retro.tabs" {...sectionStripTrack} style={retro ? { borderRadius: 5 } : undefined} role="tablist" aria-label="Workspace sections">
          {retro ? null : <SectionPill index={workspaceSections.findIndex(({ id }) => id === tab)} />}
          {buttons}
        </Skinned>
      )}
    </div>
  )
}

import { style, systemColor, useSystemScheme, type SFSymbolName } from 'one'
import * as UI from 'one/ui'
import { macOS } from 'one/macos'
import { useEffect, useState } from 'react'
import { column, fill, row, singleLine } from '~/interface/layout'
import { WorkspaceGlass } from '~/ui/WorkspaceGlass'
import {
  formatShortcutGlyphs,
  resetMacShortcutOverrides,
  setMacDensity,
  setMacShortcutOverride,
  setMacWindowTranslucency,
  useMacDensity,
  useMacShortcutOverrides,
  useMacWindowTranslucency,
  type MacDensity,
} from '~/interface/tm/macPrefs'
import { desktopCommands } from '~/interface/tm/desktopCommands'
import { workspaceCommandId, workspaceSections, type ShellTab } from '~/interface/tm/workspace/sections'
import { SettingsPane } from './SettingsScreenChrome'
import { PressRow, Section, SettingsIconBadge } from './SettingsScreenRows'

const previewGrid = style(row, {
  padding: 12,
  gap: 12,
  alignItems: 'stretch',
})
const densityOption = style(column, fill, {
  alignItems: 'center',
  gap: 6,
  userSelect: 'none',
})
const previewThumb = style(column, {
  width: '100%',
  height: 88,
  borderRadius: 10,
  padding: 7,
  gap: 5,
  overflow: 'hidden',
  borderWidth: 2,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.12), rgba(255, 255, 255, 0.12))',
})
const previewThumbSelected = style(previewThumb, {
  borderColor: '#0A84FF',
})
const thumbLabel = style(singleLine, {
  fontSize: 12,
  lineHeight: '16px',
  fontWeight: '400',
  color: systemColor.secondaryLabel,
})
const thumbLabelSelected = style(thumbLabel, {
  fontWeight: '600',
  color: systemColor.label,
})
const thumbShell = style(row, fill, {
  borderRadius: 6,
  overflow: 'hidden',
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.1), rgba(255, 255, 255, 0.14))',
})
const thumbSidebar = style(column, {
  width: 58,
  padding: 5,
  gap: 4,
  borderWidth: 0,
  borderRightWidth: 0.5,
  borderStyle: 'solid',
  borderRightColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.1))',
})
const thumbDots = style(row, { gap: 3, marginBottom: 3 })
const thumbDot = style({ width: 5, height: 5, borderRadius: 3 })
const thumbBar = style({ height: 5, borderRadius: 2.5, backgroundColor: 'light-dark(rgba(0,0,0,0.16), rgba(255,255,255,0.22))' })
const thumbBarActive = style({ height: 8, borderRadius: 3.5, backgroundColor: 'rgba(10, 132, 255, 0.34)' })
const thumbDetail = style(column, fill, { padding: 6, gap: 5, justifyContent: 'space-between' })
const thumbCard = style(column, {
  borderRadius: 5,
  padding: 5,
  gap: 3,
  backgroundColor: 'light-dark(rgba(255, 255, 255, 0.85), rgba(255, 255, 255, 0.1))',
})
const thumbComposer = style(row, {
  height: 16,
  borderRadius: 8,
  paddingInline: 6,
  alignItems: 'center',
  justifyContent: 'space-between',
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.1), rgba(255, 255, 255, 0.16))',
  backgroundColor: 'light-dark(rgba(255, 255, 255, 0.72), rgba(255, 255, 255, 0.12))',
})

const toggleRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 12,
  minHeight: 40,
  paddingInline: 14,
  paddingBlock: 8,
})
const rowLeading = style(row, fill, { alignItems: 'center', gap: 10, minWidth: 0 })
const rowCopy = style(column, fill, { minWidth: 0, gap: 1 })
const rowLabel = style(singleLine, { fontSize: 13, lineHeight: '17px', color: systemColor.label })
const rowCaption = style(singleLine, { fontSize: 11, lineHeight: '15px', color: systemColor.secondaryLabel })

// Live interactive Composer preview card framed over a soft macOS wallpaper backdrop
const composerPreviewStage = style(column, {
  borderRadius: 14,
  padding: 20,
  alignItems: 'center',
  justifyContent: 'center',
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.12))',
})
const composerPreviewShell = style(row, {
  width: '100%',
  height: 40,
  paddingInline: 12,
  alignItems: 'center',
  gap: 8,
})
const composerPreviewInput = style(fill, {
  minWidth: 0,
  height: 28,
  border: 0,
  outline: 'none',
  backgroundColor: 'transparent',
  fontSize: 13,
  color: systemColor.label,
})
const previewSendCircle = style(row, {
  width: 24,
  height: 24,
  borderRadius: 12,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  backgroundColor: '#0A84FF',
})

// Live interactive Quick Switch HUD preview (⌃Tab)
const quickSwitchStage = style(column, {
  borderRadius: 12,
  margin: 14,
  padding: 14,
  alignItems: 'center',
  justifyContent: 'center',
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.12))',
})
const quickSwitchHud = style(column, {
  width: '100%',
  padding: 6,
  gap: 2,
})
const quickSwitchRow = style(row, {
  alignItems: 'center',
  gap: 10,
  height: 36,
  paddingInline: 10,
  borderRadius: 10,
  userSelect: 'none',
})
const quickSwitchRowActive = style(quickSwitchRow, {
  backgroundColor: '#0A84FF',
})
const quickSwitchTitle = style(singleLine, {
  fontSize: 13,
  lineHeight: '16px',
  fontWeight: '500',
  color: systemColor.label,
})
const quickSwitchTitleActive = style(quickSwitchTitle, { color: '#ffffff', fontWeight: '600' })
const quickSwitchMeta = style(singleLine, {
  fontSize: 11,
  lineHeight: '14px',
  color: systemColor.secondaryLabel,
})
const quickSwitchMetaActive = style(quickSwitchMeta, { color: 'rgba(255, 255, 255, 0.82)' })
const quickSwitchBadge = style(singleLine, {
  fontSize: 11,
  lineHeight: '14px',
  fontWeight: '500',
  color: systemColor.tertiaryLabel,
  fontVariantNumeric: 'tabular-nums',
})
const quickSwitchBadgeActive = style(quickSwitchBadge, { color: 'rgba(255, 255, 255, 0.9)' })

const QUICK_SWITCH_SAMPLES: readonly {
  id: string
  title: string
  meta: string
  badge: string
  systemName: SFSymbolName
  color: string
}[] = [
  { id: 's1', title: 'tile-renderer-release-verification', meta: 'mac-studio, main', badge: 'now', systemName: 'sparkles', color: '#0A84FF' },
  { id: 's2', title: 'team-machine-mac-polish', meta: 'mac-7, tm/mac-polish', badge: '2m', systemName: 'macwindow', color: '#5E5CE6' },
  { id: 's3', title: 'one-v3-host-bindings', meta: 'mac-4, main', badge: '14m', systemName: 'hammer.fill', color: '#30D158' },
]

// Shortcuts recorder styles
const shortcutPill = style(row, {
  minWidth: 74,
  height: 24,
  paddingInline: 10,
  borderRadius: 6,
  alignItems: 'center',
  justifyContent: 'center',
  userSelect: 'none',
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.1), rgba(255, 255, 255, 0.14))',
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.08))',
    hover: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.14))',
  },
})
const shortcutPillRecording = style(shortcutPill, {
  borderColor: '#0A84FF',
  backgroundColor: '#0A84FF',
})
const shortcutText = style(singleLine, {
  fontSize: 12,
  lineHeight: '16px',
  fontWeight: '500',
  color: systemColor.label,
  fontVariantNumeric: 'tabular-nums',
})
const shortcutRecordingText = style(shortcutText, { color: '#ffffff', fontWeight: '600' })
const shortcutEmptyText = style(shortcutText, { color: systemColor.tertiaryLabel })

type CommandId = keyof typeof desktopCommands.commands

type ShortcutDef = {
  id: CommandId
  label: string
  defaultShortcut: string
  systemName: SFSymbolName
  color: string
}

const SECTION_SHORTCUT_STYLE: Record<ShellTab, { systemName: SFSymbolName; color: string }> = {
  chats: { systemName: 'bubble.left.fill', color: '#30D158' },
  feed: { systemName: 'tray.fill', color: '#FF9F0A' },
  dashboard: { systemName: 'gauge.with.dots.needle.67percent', color: '#32ADE6' },
  tasks: { systemName: 'checklist', color: '#AF52DE' },
  code: { systemName: 'chevron.left.forwardslash.chevron.right', color: '#FF375F' },
}

const SHORTCUT_META: readonly { id: CommandId; systemName: SFSymbolName; color: string }[] = [
  { id: 'chat.new', systemName: 'square.and.pencil', color: '#0A84FF' },
  { id: 'chat.previous', systemName: 'chevron.left', color: '#5E5CE6' },
  { id: 'chat.next', systemName: 'chevron.right', color: '#5E5CE6' },
  ...workspaceSections.map(({ id }) => ({ id: workspaceCommandId(id), ...SECTION_SHORTCUT_STYLE[id] })),
  { id: 'workspace.sidebar', systemName: 'sidebar.left', color: '#8E8E93' },
  { id: 'terminal.detach', systemName: 'terminal.fill', color: '#636366' },
]

const SHORTCUT_DEFS: readonly ShortcutDef[] = SHORTCUT_META.map((meta) => {
  const command = desktopCommands.commands[meta.id]
  return {
    ...meta,
    label: command.label,
    defaultShortcut: command.shortcut ?? '',
  }
})

function formatRecordedShortcut(event: {
  key: string
  ctrlKey: boolean
  altKey: boolean
  shiftKey: boolean
  metaKey: boolean
}): string | null {
  const key = event.key
  if (key === 'Meta' || key === 'Control' || key === 'Alt' || key === 'Shift') return null
  const mods: string[] = []
  if (event.metaKey) mods.push('Mod')
  if (event.ctrlKey) mods.push('Ctrl')
  if (event.altKey) mods.push('Alt')
  if (event.shiftKey) mods.push('Shift')
  if (!mods.length) return null
  const label = key.length === 1 ? key.toUpperCase() : key === ' ' ? 'Space' : key
  return [...mods, label].join('+')
}

const LIGHT_WALLPAPER = 'linear-gradient(135deg, #d8b59a 0%, #c8a8bc 52%, #9aa8d2 100%)'
const DARK_WALLPAPER = 'linear-gradient(135deg, #33436e 0%, #4b3963 52%, #2b4d63 100%)'

function DensityThumbnail({
  mode,
  selected,
  translucent,
  dark,
  onSelect,
}: {
  mode: MacDensity
  selected: boolean
  translucent: boolean
  dark: boolean
  onSelect: () => void
}) {
  const compact = mode === 'compact'
  return (
    <UI.Button
      {...densityOption}
      aria-label={`${compact ? 'Compact' : 'Comfortable'} window layout`}
      aria-pressed={selected}
      onClick={onSelect}
    >
      <div
        {...(selected ? previewThumbSelected : previewThumb)}
        style={
          translucent
            ? { backgroundImage: dark ? DARK_WALLPAPER : LIGHT_WALLPAPER }
            : { backgroundColor: dark ? '#1c1c1e' : '#ececef' }
        }
      >
        <div {...thumbShell}>
          <div
            {...thumbSidebar}
            style={{
              width: compact ? 44 : 58,
              backgroundColor: translucent
                ? 'light-dark(rgba(255, 255, 255, 0.42), rgba(30, 30, 34, 0.55))'
                : 'light-dark(rgba(242, 242, 246, 0.95), rgba(34, 34, 38, 0.95))',
            }}
          >
            <div {...thumbDots}>
              <div {...thumbDot} style={{ backgroundColor: '#FF5F57' }} />
              <div {...thumbDot} style={{ backgroundColor: '#FEBC2E' }} />
              <div {...thumbDot} style={{ backgroundColor: '#28C840' }} />
            </div>
            <div {...thumbBarActive} />
            <div {...thumbBar} style={{ width: '82%' }} />
            <div {...thumbBar} style={{ width: '68%' }} />
            {compact ? <div {...thumbBar} style={{ width: '74%' }} /> : null}
          </div>
          <div
            {...thumbDetail}
            style={{
              backgroundColor: translucent
                ? 'light-dark(rgba(255, 255, 255, 0.25), rgba(18, 18, 22, 0.45))'
                : 'light-dark(#ffffff, #121214)',
            }}
          >
            <div {...column} style={{ gap: compact ? 3 : 5, paddingTop: 2 }}>
              <div {...thumbBar} style={{ width: '52%' }} />
              <div {...thumbBar} style={{ width: '86%', opacity: 0.6 }} />
              <div {...thumbBar} style={{ width: '70%', opacity: 0.55 }} />
              {compact ? <div {...thumbBar} style={{ width: '64%', opacity: 0.5 }} /> : null}
            </div>
            <div {...thumbComposer}>
              <div {...thumbBar} style={{ width: '48%', opacity: 0.45 }} />
              <div style={{ width: 8, height: 8, borderRadius: 4, backgroundColor: '#0A84FF' }} />
            </div>
          </div>
        </div>
      </div>
      <span {...(selected ? thumbLabelSelected : thumbLabel)}>{compact ? 'Compact' : 'Comfortable'}</span>
    </UI.Button>
  )
}

export function MacWindowSettingsPane() {
  const density = useMacDensity()
  const translucent = useMacWindowTranslucency()
  const dark = useSystemScheme() === 'dark'
  const [quickIndex, setQuickIndex] = useState(0)

  return (
    <SettingsPane id="window">
      <Section
        title="Layout"
        footer="Changes preview here and apply live to your open workspace window."
      >
        <div {...previewGrid}>
          <DensityThumbnail
            mode="comfortable"
            selected={density === 'comfortable'}
            translucent={translucent}
            dark={dark}
            onSelect={() => setMacDensity('comfortable')}
          />
          <DensityThumbnail
            mode="compact"
            selected={density === 'compact'}
            translucent={translucent}
            dark={dark}
            onSelect={() => setMacDensity('compact')}
          />
        </div>
        <div {...toggleRow}>
          <div {...rowLeading}>
            <SettingsIconBadge systemName="sparkles" color="#32ADE6" />
            <div {...rowCopy}>
              <span {...rowLabel}>Window Translucency</span>
              <span {...rowCaption}>Let macOS Liquid Glass material carry through the detail pane</span>
            </div>
          </div>
          <macOS.Toggle
            accessibilityLabel="Window Translucency"
            label=""
            isOn={translucent}
            onIsOnChange={({ isOn }: { isOn: boolean }) => setMacWindowTranslucency(isOn)}
          />
        </div>
      </Section>

      <Section
        title="Quick Switch"
        footer="Cycle active sessions across your fleet without lifting your hands from the keyboard."
      >
        <div {...quickSwitchStage} style={{ backgroundImage: dark ? DARK_WALLPAPER : LIGHT_WALLPAPER }}>
          <WorkspaceGlass radius={14} interactive style={{ width: '100%', maxWidth: 420 }}>
            <div {...quickSwitchHud}>
              {QUICK_SWITCH_SAMPLES.map((sample, index) => {
                const active = index === quickIndex
                return (
                  <UI.Button
                    key={sample.id}
                    {...(active ? quickSwitchRowActive : quickSwitchRow)}
                    aria-label={`Preview quick switch to ${sample.title}`}
                    aria-pressed={active}
                    onClick={() => setQuickIndex(index)}
                  >
                    <SettingsIconBadge systemName={sample.systemName} color={sample.color} />
                    <div {...rowCopy}>
                      <span {...(active ? quickSwitchTitleActive : quickSwitchTitle)}>{sample.title}</span>
                      <span {...(active ? quickSwitchMetaActive : quickSwitchMeta)}>{sample.meta}</span>
                    </div>
                    <span {...(active ? quickSwitchBadgeActive : quickSwitchBadge)}>
                      {active ? '⏎' : sample.badge}
                    </span>
                  </UI.Button>
                )
              })}
            </div>
          </WorkspaceGlass>
        </div>
        <div {...toggleRow}>
          <div {...rowLeading}>
            <SettingsIconBadge systemName="arrow.left.arrow.right" color="#FF9F0A" />
            <div {...rowCopy}>
              <span {...rowLabel}>Cycle Preview</span>
              <span {...rowCaption}>Jump between recent chats with ⌘[ and ⌘]</span>
            </div>
          </div>
          <macOS.Button
            title="Next Session"
            onPress={() => setQuickIndex((current) => (current + 1) % QUICK_SWITCH_SAMPLES.length)}
            style={{ width: 108, height: 24 }}
          />
        </div>
      </Section>
    </SettingsPane>
  )
}

export function MacChatsPreviewCard() {
  const [sample, setSample] = useState('')
  const dark = useSystemScheme() === 'dark'
  return (
    <div {...composerPreviewStage} style={{ backgroundImage: dark ? DARK_WALLPAPER : LIGHT_WALLPAPER }}>
      <WorkspaceGlass radius={20} interactive style={{ width: '100%', maxWidth: 420 }}>
        <div {...composerPreviewShell}>
          <macOS.Image systemName="magnifyingglass" size={14} tintColor={systemColor.secondaryLabel} />
          <input
            {...composerPreviewInput}
            aria-label="Try live composer preview"
            placeholder="Try typing a message or command…"
            value={sample}
            onChange={(event) => setSample(event.currentTarget.value)}
          />
          {sample ? (
            <UI.Button
              {...previewSendCircle}
              aria-label="Clear preview text"
              onClick={() => setSample('')}
            >
              <macOS.Image systemName="arrow.up" size={12} tintColor="#ffffff" />
            </UI.Button>
          ) : (
            <macOS.Image systemName="mic" size={14} tintColor={systemColor.secondaryLabel} />
          )}
        </div>
      </WorkspaceGlass>
    </div>
  )
}

export function MacShortcutsSettingsPane() {
  const overrides = useMacShortcutOverrides()
  const [recordingId, setRecordingId] = useState<string | null>(null)
  const hasCustom = Object.keys(overrides).length > 0

  useEffect(() => {
    if (!recordingId) return
    const onKeyDown = (event: Event) => {
      if (
        !('key' in event) ||
        !('metaKey' in event) ||
        !('ctrlKey' in event) ||
        !('altKey' in event) ||
        !('shiftKey' in event)
      ) {
        return
      }
      const key = typeof event.key === 'string' ? event.key : ''
      event.preventDefault()
      event.stopPropagation()
      if (key === 'Escape') {
        setRecordingId(null)
        return
      }
      if (key === 'Backspace' || key === 'Delete') {
        setMacShortcutOverride(recordingId, '')
        setRecordingId(null)
        return
      }
      const recorded = formatRecordedShortcut({
        key,
        ctrlKey: Boolean(event.ctrlKey),
        altKey: Boolean(event.altKey),
        shiftKey: Boolean(event.shiftKey),
        metaKey: Boolean(event.metaKey),
      })
      if (recorded) {
        setMacShortcutOverride(recordingId, recorded)
        setRecordingId(null)
      }
    }
    window.addEventListener('keydown', onKeyDown, true)
    return () => window.removeEventListener('keydown', onKeyDown, true)
  }, [recordingId])

  return (
    <SettingsPane id="shortcuts">
      <Section
        title="Navigation & Commands"
        footer="Click any shortcut pill and press a new key combination. Press Escape to cancel or Delete to clear."
      >
        {SHORTCUT_DEFS.map((item) => {
          const recording = recordingId === item.id
          const rawValue = item.id in overrides ? overrides[item.id] : item.defaultShortcut
          const value = rawValue ? formatShortcutGlyphs(rawValue) : ''
          return (
            <div key={item.id} {...toggleRow}>
              <div {...rowLeading}>
                <SettingsIconBadge systemName={item.systemName} color={item.color} />
                <span {...rowLabel}>{item.label}</span>
              </div>
              <UI.Button
                {...(recording ? shortcutPillRecording : shortcutPill)}
                aria-label={`Record shortcut for ${item.label}`}
                onClick={() => setRecordingId(recording ? null : item.id)}
              >
                <span {...(recording ? shortcutRecordingText : value ? shortcutText : shortcutEmptyText)}>
                  {recording ? 'Type Keys' : value || 'None'}
                </span>
              </UI.Button>
            </div>
          )
        })}
      </Section>
      {hasCustom ? (
        <Section>
          <PressRow label="Reset Shortcuts to Defaults" onPress={resetMacShortcutOverrides} />
        </Section>
      ) : null}
    </SettingsPane>
  )
}

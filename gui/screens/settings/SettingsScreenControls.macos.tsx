import { style, systemColor, type SFSymbolName } from 'one'
import { macOS } from 'one/macos'
import type { ReactNode } from 'react'
import { column, fill, row, singleLine } from '~/interface/layout'
import { CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import { useAppSkinId } from '~/interface/skins/skinPref'
import type { PreferenceChoicesProps, SplitRowProps } from './SettingsPresentationTypes'

const preference = style(row, {
  alignItems: 'center',
  gap: 12,
  minHeight: 40,
  paddingInline: 14,
  paddingBlock: 8,
})
const preferenceCopy = style(column, fill, { minWidth: 0, gap: 1 })
const preferenceLabel = style(singleLine, {
  fontSize: 13,
  lineHeight: '17px',
  color: systemColor.label,
})
const subtitleText = style(singleLine, {
  minWidth: 0,
  fontSize: 12,
  lineHeight: '16px',
  color: systemColor.secondaryLabel,
})
const splitRow = style(row, {
  alignItems: 'center',
  justifyContent: 'flex-end',
  gap: 8,
  minHeight: 40,
  paddingInline: 14,
  paddingBlock: 8,
})
const badgeFrame = style(row, {
  width: 22,
  height: 22,
  borderRadius: 6,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
})
const CHROME_UI_TEXT_STYLE = { fontFamily: CHROME_FONT_UI } as const

export function SplitRow({ left, right }: SplitRowProps) {
  return (
    <div {...splitRow}>
      <macOS.Button
        title={left.label}
        testID={left.testID}
        prominent={!left.danger}
        onPress={left.onPress}
        style={{ width: Math.max(88, left.label.length * 7.2 + 24), height: 24 }}
      />
      <macOS.Button
        title={right.label}
        testID={right.testID}
        onPress={right.onPress}
        style={{ width: Math.max(88, right.label.length * 7.2 + 24), height: 24 }}
      />
    </div>
  )
}

function MacPreferenceChoices({ label, options }: PreferenceChoicesProps) {
  const isChrome = useAppSkinId() === 'chrome'
  const selectedIndex = Math.max(0, options.findIndex((option) => option.selected))
  const subtitle = options[selectedIndex]?.subtitle
  const longest = options.reduce((max, option) => Math.max(max, option.title.length), 8)
  const popupWidth = Math.min(220, Math.max(126, longest * 7.5 + 46))
  return (
    <div {...preference}>
      <div {...preferenceCopy}>
        <span {...preferenceLabel} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
          {label}
        </span>
        {subtitle ? (
          <span {...subtitleText} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
            {subtitle}
          </span>
        ) : null}
      </div>
      <macOS.PopUpButton
        accessibilityLabel={label}
        labels={options.map((option) => option.title)}
        selectedIndex={selectedIndex}
        onChange={({ selectedIndex: next }: { selectedIndex: number }) => options[next]?.onPress()}
        style={{ width: popupWidth, height: 24, flexShrink: 0 }}
      />
    </div>
  )
}

export function renderPreferenceChoices(
  props: PreferenceChoicesProps,
  _renderFallbackList: (options: PreferenceChoicesProps['options']) => ReactNode,
) {
  return <MacPreferenceChoices {...props} />
}

export function SettingsIconBadge({ systemName, color }: { systemName: SFSymbolName; color: string }) {
  return (
    <div {...badgeFrame} style={{ backgroundColor: color }}>
      <macOS.Image systemName={systemName} size={13} tintColor="#ffffff" />
    </div>
  )
}

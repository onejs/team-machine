import { memo, type ReactNode } from 'react'
import { One, style, systemColor, type SFSymbolName } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { column, fill, row, textSize } from '~/interface/layout'
import { CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import { useAppSkinId } from '~/interface/skins/skinPref'
import type { PreferenceChoicesProps, SplitAction, SplitRowProps } from './SettingsPresentationTypes'

const ios = process.env.VXRN_PLATFORM === 'ios'
const android = One.platform === 'android'
const iosBody = { fontSize: 17, lineHeight: '22px' }
const pressedCell = ios ? systemColor.systemGray3 : 'var(--color3)'

const splitActions = style(row, { alignItems: 'stretch', minHeight: 52 })
const splitDivider = style(column, {
  width: 'var(--hairline)',
  marginTop: 'var(--c-space-2)',
  marginBottom: 'var(--c-space-2)',
  backgroundColor: 'var(--color5)',
  opacity: 0.7,
  ...(ios && { backgroundColor: systemColor.separator, opacity: 1 }),
})
const splitAction = style(row, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  padding: 'var(--c-space-3) var(--c-space-3-5)',
  backgroundColor: { active: pressedCell },
})
const splitActionLabel = style(textSize[5], ios ? iosBody : {})
const choiceTiles = style(column, { gap: 2, backgroundColor: 'var(--color2)' })
const badgeFrame = style(row, {
  width: 29,
  height: 29,
  borderRadius: 7,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
})

const SplitHalf = memo(function SplitHalf({ testID, label, onPress, danger }: SplitAction) {
  const isChrome = useAppSkinId() === 'chrome'
  return (
    <UI.Button {...splitAction} data-testid={testID} onClick={onPress} aria-label={label}>
      <span
        {...splitActionLabel}
        style={{
          color: danger ? (ios ? systemColor.systemRed : 'var(--red10)') : 'var(--accent10)',
          ...(isChrome ? { fontFamily: CHROME_FONT_UI, fontWeight: '600' } : undefined),
        }}
      >
        {label}
      </span>
    </UI.Button>
  )
})

export const SplitRow = memo(function SplitRow({ left, right }: SplitRowProps) {
  return (
    <div {...splitActions}>
      <SplitHalf {...left} />
      <div {...splitDivider} />
      <SplitHalf {...right} />
    </div>
  )
})

export function renderPreferenceChoices(
  props: PreferenceChoicesProps,
  renderFallbackList: (options: PreferenceChoicesProps['options']) => ReactNode,
) {
  const rows = renderFallbackList(props.options)
  return android ? <div {...choiceTiles}>{rows}</div> : rows
}

export function SettingsIconBadge({ systemName, color }: { systemName: SFSymbolName; color: string }) {
  return (
    <div {...badgeFrame} style={{ backgroundColor: color }}>
      {ios ? (
        <iOS.Image
          systemName={systemName}
          style={{ width: 29, height: 29 }}
          swiftStyle={{
            fontSize: 16,
            fontWeight: 'semibold',
            foregroundStyle: '#ffffff',
            frameWithWidthAndHeightAndAlignment: { width: 29, height: 29, alignment: 'center' },
          }}
        />
      ) : null}
    </div>
  )
}

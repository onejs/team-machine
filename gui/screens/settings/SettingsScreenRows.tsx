import { Children, Fragment, isValidElement, memo, type ReactNode } from 'react'
import { Check, ChevronRight } from '~/interface/icons/lucide'
import { CheckIcon } from '~/interface/icons/phosphor/CheckIcon'
import { CaretRightIcon } from '~/interface/icons/phosphor/CaretRightIcon'
import { MOBILE_CONNECTION_DOT_SIZE } from '~/interface/tm/mobile/mobileVisualTokens'
import type {
  ChoiceRowProps,
  InfoRowProps,
  NavRowProps,
  PreferenceChoicesProps,
  PressRowProps,
  SettingsRowProps,
  SettingsSectionProps,
  SplitAction,
  SplitRowProps,
  SwitchRowProps,
} from './SettingsPresentationTypes'
import { One, style, systemColor } from 'one'
import * as UI from 'one/ui'
import { useShadowScheme } from '~/interface/tm/style'
import { useAppSkinId, useDeviceTiltValues } from '~/interface/skins/skinPref'
import { CHROME_FONT_MONO, CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import {
  RETRO_SETTINGS_ACCENT,
  RETRO_SETTINGS_DIVIDER,
  RETRO_SETTINGS_TITLE,
} from '~/interface/skins/skinTokens'
import { Skinned } from 'one/skin'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { openExternalUrl } from '~/interface/platform/siteActions'
import { IS_MOBILE } from '~/features/tm/platform'
import { SettingsIconBadge } from './SettingsScreenControls'
import { ActionButton, Select, Switch } from '~/interface/tm/shellParts'

export { SettingsIconBadge }

const ios = process.env.VXRN_PLATFORM === 'ios'
// mac, web and linux share the compact desktop rows
export const compactSettings = !IS_MOBILE
const compact = compactSettings
const android = One.platform === 'android'

// the app's version, with its build when the host reports one
export const appVersionLabel = () =>
  [One.AppInfo.version ?? 'Unknown', One.AppInfo.build && `(${One.AppInfo.build})`].filter(Boolean).join(' ')
const SettingsCheck = compact ? CheckIcon : Check
const SettingsChevron = compact ? CaretRightIcon : ChevronRight

function settingsLineHeight(size: 2 | 3 | 5) {
  const token = `var(--f-lineHeight-${size})`
  // the old ios text bounds include one physical pixel beyond the theme line height.
  return ios ? `calc(${token} + var(--hairline))` : token
}

// ios 26 inset-grouped metrics, measured from a native SwiftUI list in this app:
// 17pt body and headline, 15pt subheadline and footer, 26pt cell corners.
const iosBody = { fontSize: 17, lineHeight: '22px' }
const iosSubheadline = { fontSize: 15, lineHeight: '20px' }

export const settingsProse = style(textSize[3], {
  color: 'var(--color11)',
  lineHeight: '20px',
  ...(ios && { ...iosSubheadline, color: systemColor.label }),
  ...(compact && { color: systemColor.label, fontSize: 13, lineHeight: '18px' }),
})
export const settingsNote = style(
  settingsProse,
  ios || compact ? { color: systemColor.secondaryLabel } : { color: 'var(--color10)' },
)
export const settingsError = style(settingsProse, { color: ios || compact ? systemColor.systemRed : 'var(--red10)' })
export const settingsSuccess = style(settingsProse, { color: ios || compact ? systemColor.systemGreen : 'var(--green10)' })
// native text resolves neither the theme's mono variable nor ui-monospace.
export const settingsMono = style(
  ios ? { fontFamily: 'Menlo', fontSize: 14 } : compact ? { fontFamily: 'Menlo', fontSize: 12 } : { fontFamily: 'var(--f-family-mono)' },
)
export const settingsCode = style(settingsProse, settingsMono, { userSelect: 'text' })

const disabledActionRow = style(row, {
  alignItems: 'center',
  gap: compact ? 10 : 'var(--c-space-3)',
  padding: compact ? '8px 14px' : 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: compact ? 40 : 52,
})
// a pressed ios cell takes a system gray highlight, as UITableViewCell does.
const pressedCell = ios ? systemColor.systemGray3 : 'var(--color3)'
const actionRow = style(disabledActionRow, {
  ...(compact && { userSelect: 'none' }),
  backgroundColor: compact
    ? { default: 'transparent', hover: 'light-dark(rgba(0, 0, 0, 0.035), rgba(255, 255, 255, 0.05))', active: 'light-dark(rgba(0, 0, 0, 0.065), rgba(255, 255, 255, 0.09))' }
    : { active: pressedCell },
})
const choiceRow = style(actionRow, { minHeight: compact ? 40 : 56 })

const accentDot = style(column, {
  width: MOBILE_CONNECTION_DOT_SIZE,
  height: MOBILE_CONNECTION_DOT_SIZE,
  borderRadius: 999,
})

const section = style(column, { gap: compact ? 6 : 'var(--c-space-2)' })

// header and footer text share the rows' leading edge.
const sectionTitle = style(textSize[2], {
  color: 'var(--color10)',
  fontWeight: '600',
  lineHeight: compact ? '17px' : settingsLineHeight(2),
  paddingLeft: compact ? 4 : 'var(--c-space-3-5)',
  paddingRight: compact ? 4 : 'var(--c-space-3-5)',
  letterSpacing: 0,
  ...(ios && { ...iosBody, color: systemColor.secondaryLabel }),
  ...(compact && { fontSize: 13, color: systemColor.secondaryLabel }),
})

// android groups its rows as material's expressive list: each row a tile on the
// tinted page, two pixels apart, the group's ends rounded large
const sectionContent = style(column, {
  backgroundColor: ios
    ? systemColor.secondarySystemGroupedBackground
    : compact
      ? 'light-dark(#ffffff, rgba(255, 255, 255, 0.06))'
      : 'transparent',
  gap: ios || compact ? undefined : 2,
  borderRadius: ios ? 26 : compact ? 12 : 24,
  overflow: 'hidden',
})

const sectionFooter = style(textSize[2], {
  color: 'var(--color10)',
  lineHeight: compact ? '15px' : '18px',
  paddingLeft: compact ? 4 : 'var(--c-space-3-5)',
  paddingRight: compact ? 4 : 'var(--c-space-3-5)',
  paddingTop: compact ? 1 : 'var(--c-space-0-5)',
  ...(ios && { ...iosSubheadline, color: systemColor.secondaryLabel }),
  ...(compact && { fontSize: 11, color: systemColor.secondaryLabel }),
})

const choiceCopy = style(column, fill, { minWidth: 0, gap: compact ? 1 : 'var(--c-space-0-5)' })

// a row's title and the wrapping detail under it, sized like the platform's own settings rows
export const settingsRowTitle = style(textSize[5], {
  color: 'var(--color12)',
  lineHeight: compact ? '17px' : settingsLineHeight(5),
  ...(ios && { ...iosBody, color: systemColor.label }),
  ...(compact && { fontSize: 13, color: systemColor.label }),
})

export const settingsRowDetail = style(textSize[3], {
  minWidth: 0,
  color: 'var(--color10)',
  lineHeight: compact ? '16px' : settingsLineHeight(3),
  ...(ios && { ...iosSubheadline, color: systemColor.secondaryLabel }),
  ...(compact && { fontSize: 12, color: systemColor.secondaryLabel }),
})
const choiceSubtitle = style(settingsRowDetail, singleLine)

// ios 26 insets the hairline from both edges of the cell.
const rowSeparator = style(column, {
  height: compact ? 0.5 : 'var(--hairline)',
  marginLeft: compact ? 14 : 'var(--c-space-3-5)',
  backgroundColor: compact ? 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.09))' : 'var(--color5)',
  opacity: compact ? 1 : 0.7,
  ...(compact && { marginRight: 14 }),
  ...(ios && { marginRight: 'var(--c-space-3-5)', backgroundColor: systemColor.separator, opacity: 1 }),
})

const settingsRow = style(row, {
  alignItems: 'center',
  gap: compact ? 10 : 'var(--c-space-3)',
  padding: compact ? '8px 14px' : 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: compact ? 40 : 56,
})

const actionLabel = style(
  textSize[5],
  fill,
  singleLine,
  ios ? iosBody : compact ? { fontSize: 13, lineHeight: '17px', fontWeight: '500' } : {},
)

const infoRow = style(row, {
  alignItems: 'center',
  justifyContent: compact ? 'space-between' : undefined,
  gap: compact ? 10 : 'var(--c-space-3)',
  padding: compact ? '8px 14px' : 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: compact ? 40 : 52,
})

const infoLabel = style(textSize[5], fill, {
  color: 'var(--color12)',
  ...(ios && { ...iosBody, color: systemColor.label }),
  ...(compact && { fontSize: 13, lineHeight: '17px', color: systemColor.label }),
})

export const settingsRowValue = style(textSize[4], {
  color: 'var(--color10)',
  fontVariant: 'tabular-nums',
  ...(ios && { ...iosBody, color: systemColor.secondaryLabel }),
  ...(compact && { fontSize: 13, lineHeight: '17px', color: systemColor.secondaryLabel }),
})

const CHROME_SECTION_TITLE_STYLE = {
  fontFamily: CHROME_FONT_UI,
  fontWeight: '700',
  fontSize: compact ? 12 : 13,
  lineHeight: compact ? '16px' : '18px',
  letterSpacing: 0.8,
  textTransform: 'uppercase',
} as const
const CHROME_UI_TEXT_STYLE = { fontFamily: CHROME_FONT_UI } as const
const CHROME_MONO_TEXT_STYLE = { fontFamily: CHROME_FONT_MONO, fontSize: compact ? 12 : 14 } as const

function flattenChildren(children: ReactNode): ReactNode[] {
  return Children.toArray(children).flatMap((child) => {
    if (child === null || child === undefined || typeof child === 'boolean') return []
    if (isValidElement<{ children?: ReactNode }>(child) && child.type === Fragment) {
      return flattenChildren(child.props.children)
    }
    return [child]
  })
}

function childrenWithSeparators(children: ReactNode, retro = false, dark = false) {
  const items = flattenChildren(children)
  const retroDividerStyle = retro
    ? {
        marginLeft: 0,
        marginRight: 0,
        height: 1,
        backgroundColor: RETRO_SETTINGS_DIVIDER[dark ? 'dark' : 'light'],
        opacity: 1,
      }
    : undefined
  return items.map((child, i) =>
    compact ? (
      <Fragment key={i}>
        {i > 0 && retro ? <div {...rowSeparator} style={retroDividerStyle} /> : null}
        {child}
      </Fragment>
    ) : (
      <div {...(android ? rowTile : column)} key={i}>
        {i > 0 && !android ? <div {...rowSeparator} style={retroDividerStyle} /> : null}
        {child}
      </div>
    ),
  )
}

const rowTile = style(column, { backgroundColor: 'var(--color1)', borderRadius: 4, overflow: 'hidden' })

export const Section = memo(function Section({
  testID,
  title,
  footer,
  children,
}: SettingsSectionProps) {
  const skinId = useAppSkinId()
  const dark = useShadowScheme() === 'dark'
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  // static studio reflection angle on scrolling settings cards so gyro never forces full-list redraws.
  const tilt = useDeviceTiltValues(false)
  const items = flattenChildren(children)
  if (compact && !items.length && !title && !footer) return null
  const retroTitleStyle = isRetro
    ? {
        color: RETRO_SETTINGS_TITLE[dark ? 'dark' : 'light'],
        fontWeight: '700' as const,
        fontSize: compact ? 13 : 15,
        lineHeight: compact ? '17px' : '20px',
      }
    : undefined
  const retroFooterStyle = isRetro
    ? { color: RETRO_SETTINGS_TITLE[dark ? 'dark' : 'light'] }
    : undefined
  return (
    <div {...section} data-testid={testID}>
      {title ? (
        <span {...sectionTitle} style={isChrome ? CHROME_SECTION_TITLE_STYLE : retroTitleStyle}>
          {title}
        </span>
      ) : null}
      {!compact || items.length ? (
        <Skinned
          skin="settings.section"
          state={
            isChrome
              ? {
                  dark: dark ? 1 : 0,
                  dpr: globalThis.devicePixelRatio || 2,
                  tiltX: tilt.tiltX,
                  tiltY: tilt.tiltY,
                }
              : isRetro
                ? { dark }
                : undefined
          }
          {...sectionContent}
          style={
            isChrome
              ? { position: 'relative', backgroundColor: 'transparent', borderWidth: 0, overflow: 'visible' }
              : isRetro
                ? { borderRadius: 10 }
                : undefined
          }
        >
          {childrenWithSeparators(children, isRetro, dark)}
        </Skinned>
      ) : null}
      {footer ? (
        <span {...sectionFooter} style={isChrome ? CHROME_UI_TEXT_STYLE : retroFooterStyle}>
          {footer}
        </span>
      ) : null}
    </div>
  )
})

// one option in a mutually-exclusive list, iOS-style: the whole row is the target
// and a checkmark marks the current one.
export const ChoiceRow = memo(function ChoiceRow({
  testID,
  title,
  subtitle,
  selected,
  disabled,
  onPress,
}: ChoiceRowProps) {
  const skinId = useAppSkinId()
  const dark = useShadowScheme() === 'dark'
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  return (
    <UI.Button
      {...choiceRow}
      data-testid={testID}
      style={{ opacity: disabled ? (compact ? 0.5 : 0.55) : 1 }}
      disabled={disabled}
      onClick={disabled ? undefined : onPress}
      aria-label={subtitle ? `${title}. ${subtitle}` : title}
      aria-selected={selected}
    >
      <div {...choiceCopy}>
        <span {...settingsRowTitle} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
          {title}
        </span>
        {subtitle ? (
          <span {...choiceSubtitle} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
            {subtitle}
          </span>
        ) : null}
      </div>
      {selected ? (
        <SettingsCheck
          size={compact ? 13 : 18}
          color={isRetro ? RETRO_SETTINGS_ACCENT[dark ? 'dark' : 'light'] : compact ? systemColor.systemBlue : 'accent10'}
        />
      ) : null}
    </UI.Button>
  )
})

const preferenceRow = style(settingsRow, { gap: 12 })
const preferencePopup = style(row, { justifyContent: 'flex-end', flexShrink: 0 })
const choiceTiles = style(column, { gap: 2, backgroundColor: 'var(--color2)' })

// desktop picks one option from a trailing popup, as macOS settings do; phones list every option
export function PreferenceChoices({ label, options }: PreferenceChoicesProps) {
  const isChrome = useAppSkinId() === 'chrome'
  if (compact) {
    const selectedIndex = Math.max(0, options.findIndex((option) => option.selected))
    const subtitle = options[selectedIndex]?.subtitle
    const longest = options.reduce((max, option) => Math.max(max, option.title.length), 8)
    return (
      <div {...preferenceRow}>
        <div {...choiceCopy}>
          <span {...settingsRowTitle} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>{label}</span>
          {subtitle ? <span {...choiceSubtitle} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>{subtitle}</span> : null}
        </div>
        {options.length < 2 ? (
          <span {...settingsRowDetail} data-testid={options[0]?.testID}>{options[0]?.title}</span>
        ) : <div {...preferencePopup} style={{ width: Math.min(220, Math.max(126, longest * 7.5 + 46)) }}>
          <Select
            label={label}
            testID={options[selectedIndex]?.testID}
            options={options.map((option, index) => ({ value: String(index), label: option.title }))}
            value={String(selectedIndex)}
            onChange={(index) => options[Number(index)]?.onPress()}
          />
        </div>}
      </div>
    )
  }
  const rows = childrenWithSeparators(options.map((option) => <ChoiceRow key={option.testID ?? option.title} {...option} />))
  return android ? <div {...choiceTiles}>{rows}</div> : rows
}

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
const desktopSplitActions = style(settingsRow, { justifyContent: 'flex-end', gap: 8 })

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

// desktop puts the pair at the row's end as buttons; phones split the row in two halves
export const SplitRow = memo(function SplitRow({ left, right }: SplitRowProps) {
  if (compact) {
    return (
      <div {...desktopSplitActions}>
        <ActionButton label={left.label} primary={!left.danger} onPress={left.onPress} testID={left.testID} />
        <ActionButton label={right.label} primary={!right.danger} onPress={right.onPress} testID={right.testID} />
      </div>
    )
  }
  return (
    <div {...splitActions}>
      <SplitHalf {...left} />
      <div {...splitDivider} />
      <SplitHalf {...right} />
    </div>
  )
})

export const Row = memo(function Row({ testID, children }: SettingsRowProps) {
  return (
    <div {...settingsRow} data-testid={testID}>
      {children}
    </div>
  )
})

const switchCopy = style(column, fill, { gap: compact ? 2 : 4, minWidth: 0, paddingBlock: compact ? 2 : 6 })
const switchWrap = style({ flexShrink: 0, marginLeft: 12 })

export const SwitchRow = memo(function SwitchRow({ testID, label, checked, disabled, error, onChange, children }: SwitchRowProps) {
  const toggle = { checked, disabled, onCheckedChange: onChange }
  return (
    <Row testID={testID}>
      <div {...switchCopy}>
        {children ?? <span {...settingsRowTitle}>{label}</span>}
        {error ? <span {...settingsError} role="alert">{error}</span> : null}
      </div>
      <div {...switchWrap}>
        {ios ? (
          <UI.Switch.Root aria-label={label} {...toggle}>
            <UI.Switch.Thumb />
          </UI.Switch.Root>
        ) : <Switch label={label} {...toggle} />}
      </div>
    </Row>
  )
})

export const PressRow = memo(function PressRow({
  testID,
  label,
  onPress,
  danger,
  accent,
  disabled,
}: PressRowProps) {
  const skinId = useAppSkinId()
  const dark = useShadowScheme() === 'dark'
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  return (
    <UI.Button
      {...(disabled ? disabledActionRow : actionRow)}
      data-testid={testID}
      style={{ opacity: disabled ? 0.5 : 1 }}
      onClick={disabled ? undefined : onPress}
      disabled={disabled}
      aria-label={label}
    >
      {accent ? (
        <div {...accentDot} style={{ backgroundColor: `var(--${accent})` }} />
      ) : null}
      <span
        {...actionLabel}
        style={{
          color: danger
            ? (ios || compact ? systemColor.systemRed : 'var(--red10)')
            : isRetro
              ? RETRO_SETTINGS_ACCENT[dark ? 'dark' : 'light']
              : compact
                ? systemColor.systemBlue
                : 'var(--accent10)',
          ...(isChrome ? { fontFamily: CHROME_FONT_UI, fontWeight: '600' } : undefined),
        }}
      >
        {label}
      </span>
    </UI.Button>
  )
})

export function PrivacyPolicyRow({ testID = 'settings-privacy' }: { testID?: string }) {
  return (
    <PressRow
      testID={testID}
      label="Privacy Policy"
      onPress={() => void openExternalUrl('https://teammachine.sh/privacy')}
    />
  )
}

export const NavRow = memo(function NavRow({
  testID,
  title,
  subtitle,
  value,
  leading,
  accent,
  onPress,
}: NavRowProps) {
  const isChrome = useAppSkinId() === 'chrome'
  const detail = [subtitle, value].filter(Boolean).join('. ')
  return (
    <UI.Button
      {...choiceRow}
      data-testid={testID}
      onClick={onPress}
      aria-label={detail ? `${title}. ${detail}` : title}
    >
      {leading}
      {accent ? (
        <div {...accentDot} style={{ backgroundColor: `var(--${accent})` }} />
      ) : null}
      <div {...choiceCopy}>
        <span {...settingsRowTitle} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
          {title}
        </span>
        {subtitle ? (
          <span {...choiceSubtitle} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
            {subtitle}
          </span>
        ) : null}
      </div>
      {value ? (
        <span {...settingsRowValue} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
          {value}
        </span>
      ) : null}
      <SettingsChevron size={compact ? 12 : ios ? 14 : 15} color={ios || compact ? systemColor.tertiaryLabel : 'color10'} />
    </UI.Button>
  )
})

export const InfoRow = memo(function InfoRow({
  testID,
  label,
  value,
  onPress,
}: InfoRowProps) {
  const isChrome = useAppSkinId() === 'chrome'
  const content = (
    <>
      <span {...infoLabel} style={isChrome ? CHROME_UI_TEXT_STYLE : undefined}>
        {label}
      </span>
      <span {...settingsRowValue} style={isChrome ? CHROME_MONO_TEXT_STYLE : undefined}>
        {value}
      </span>
    </>
  )
  if (onPress) {
    return (
      <UI.Button {...infoRow} data-testid={testID} aria-label={`${label}: ${value}`} onClick={onPress}>
        {content}
      </UI.Button>
    )
  }
  return (
    <div {...infoRow} data-testid={testID}>
      {content}
    </div>
  )
})

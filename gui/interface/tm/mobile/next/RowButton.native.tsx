import { style, systemColor, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { column, fill, lines, row, singleLine } from '~/interface/layout'
import { HostedSymbol } from '../../HostedSymbol.native'

const Swift = iOS

// SwiftUI's own colors: primary and secondary are UIKit's label and
// secondaryLabel, and half of secondary is tertiaryLabel.
export type RowSymbolColor = 'secondary' | 'blue' | 'green' | 'orange'
const TERTIARY = { kind: 'secondary', opacity: 0.5 } as const
const PLAIN_SYMBOL_COLOR: Record<RowSymbolColor, (typeof systemColor)[keyof typeof systemColor]> = {
  secondary: systemColor.secondaryLabel,
  blue: systemColor.systemBlue,
  green: systemColor.systemGreen,
  orange: systemColor.systemOrange,
}

type RowLabelProps = {
  label: string
  subtitle?: string
  symbol: SFSymbolName
  symbolColor?: RowSymbolColor
  chevron?: boolean
  dim?: boolean
  indent?: number
}

// static Swift.List form rows keep their SwiftUI button and label path.
export function RowButton({ disabled = false, zoomId, onPress, ...label }: RowLabelProps & {
  disabled?: boolean
  zoomId?: string
  onPress: () => void
}) {
  return (
    <Swift.Button
      onPress={onPress}
      swiftStyle={{
        listRowInsets: ROW_INSETS,
        disabled,
        ...(zoomId ? { matchedTransitionSource: { id: zoomId } } : null),
      }}
    >
      <SwiftRowLabel {...label} />
    </Swift.Button>
  )
}

function SwiftRowLabel({
  label,
  subtitle,
  symbol,
  symbolColor = 'secondary',
  chevron = true,
  dim = false,
  indent = 0,
}: RowLabelProps) {
  return (
    <Swift.HStack
      alignment="center"
      spacing={LABEL_SPACING}
      swiftStyle={{
        paddingLeading: indent,
        opacity: dim ? 0.5 : 1,
      }}
    >
      <Swift.Image systemName={symbol} swiftStyle={{ fontSize: 17, foregroundColor: symbolColor, ...SYMBOL_COLUMN }} />
      <Swift.VStack alignment="leading" spacing={2}>
        <Swift.Text text={label} swiftStyle={{ fontSize: 17, lineLimitWithOptionalInt: 2, foregroundColor: 'primary' }} />
        {subtitle ? (
          <Swift.Text text={subtitle} swiftStyle={{ fontSize: 15, lineLimitWithOptionalInt: 1, foregroundColor: 'secondary' }} />
        ) : null}
      </Swift.VStack>
      <Swift.Spacer />
      {chevron ? (
        <Swift.Image systemName="chevron.right" swiftStyle={{ fontSize: 13, fontWeight: 'semibold', foregroundColor: TERTIARY }} />
      ) : null}
    </Swift.HStack>
  )
}

// plain-layout row for VirtualList surfaces (Tasks, CodeBrowser).
export function RowLabel({
  label,
  subtitle,
  symbol,
  symbolColor = 'secondary',
  chevron = true,
  dim = false,
  indent = 0,
  viewTransitionName,
}: RowLabelProps & { viewTransitionName?: string }) {
  return (
    <div
      {...plainRow}
      style={{
        ...(indent ? { paddingLeft: indent } : null),
        ...(dim ? { opacity: 0.5 } : null),
        ...(viewTransitionName ? { viewTransitionName } : null),
      }}
    >
      <HostedSymbol name={symbol} size={17} color={PLAIN_SYMBOL_COLOR[symbolColor]} box={SYMBOL_WIDTH} />
      <div {...plainTextColumn}>
        <div {...plainTitle}>{label}</div>
        {subtitle ? <div {...plainSubtitle}>{subtitle}</div> : null}
      </div>
      {chevron ? (
        <HostedSymbol name="chevron.right" size={13} weight="semibold" color={systemColor.tertiaryLabel} box={14} />
      ) : null}
    </div>
  )
}

// symbols differ in width; a fixed column keeps every row's title on one edge.
export const SYMBOL_WIDTH = 24
const LABEL_SPACING = 12
const SYMBOL_COLUMN = { frameWithWidthAndHeightAndAlignment: { width: SYMBOL_WIDTH, height: SYMBOL_WIDTH, alignment: 'center' } } as const
// where a row label's title starts, past its symbol column.
export const ROW_TITLE_INSET = SYMBOL_WIDTH + LABEL_SPACING
const ROW_INSETS = { edges: 'vertical', length: 7 } as const

const plainRow = style(row, { alignItems: 'center', gap: LABEL_SPACING })
const plainTextColumn = style(column, fill, { gap: 2 })
const plainTitle = style(lines[2], { fontSize: 17, lineHeight: '22px', color: systemColor.label })
const plainSubtitle = style(singleLine, { fontSize: 15, lineHeight: '20px', color: systemColor.secondaryLabel })

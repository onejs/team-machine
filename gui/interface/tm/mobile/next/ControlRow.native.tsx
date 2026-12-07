import { systemColor, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import type { ReactNode } from 'react'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { HeaderKey } from '../../HeaderKey.native'

const Swift = iOS

// a view's controls sit bare on the list's ground at the cards' width, the way
// Apple's grouped lists float a segmented control over their sections; a card
// of their own spent a row's height on padding.
export function ControlRow({ children, footer }: { children: ReactNode; footer?: string }) {
  return (
    <Swift.Section footer={footer} swiftStyle={CONTROL_SECTION}>
      <Swift.ViewSlot name="listRowBackground">
        <Swift.HStack spacing={8}>{children}</Swift.HStack>
        <Swift.ViewSlot.Content>
          <Swift.Spacer />
        </Swift.ViewSlot.Content>
      </Swift.ViewSlot>
    </Swift.Section>
  )
}

// the row's one action beside its picker, sized to the segmented track.
export function ControlRowButton({
  label,
  symbol,
  testID,
  onPress,
}: {
  label: string
  symbol: SFSymbolName
  testID?: string
  onPress: () => void
}) {
  // the hardware console's row action is its orange key, as the timeline's new chat
  if (useAppSkinId() === 'hardware') {
    return <div data-testid={testID}><HeaderKey skin="hardware" symbol={symbol} label={label} prominent onPress={onPress} /></div>
  }
  return (
    <Swift.Button testID={testID} accessibilityLabel={label} swiftStyle={CONTROL_ROW_ACTION} onPress={onPress}>
      <Swift.Image systemName={symbol} swiftStyle={CONTROL_ROW_SYMBOL} />
    </Swift.Button>
  )
}

const CONTROL_SECTION = {
  listRowInsets: { edges: 'all', length: 0 },
  listSectionSpacingWithListSectionSpacing: 'compact',
} as const
export const CONTROL_ROW_ACTION = { buttonStyle: 'bordered', buttonBorderShape: 'circle', controlSize: 'regular' } as const
export const CONTROL_ROW_SYMBOL = { fontSize: 15, fontWeight: 'semibold', foregroundStyle: systemColor.systemBlue } as const

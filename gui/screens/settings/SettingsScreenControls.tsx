import { style, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { row } from '~/interface/layout'

const ios = process.env.VXRN_PLATFORM === 'ios'

const badgeFrame = style(row, {
  width: 29,
  height: 29,
  borderRadius: 7,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
})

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

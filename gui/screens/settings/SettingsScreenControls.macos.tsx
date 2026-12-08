import { style, type SFSymbolName } from 'one'
import { macOS } from 'one/macos'
import { row } from '~/interface/layout'

const badgeFrame = style(row, {
  width: 22,
  height: 22,
  borderRadius: 6,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
})

export function SettingsIconBadge({ systemName, color }: { systemName: SFSymbolName; color: string }) {
  return (
    <div {...badgeFrame} style={{ backgroundColor: color }}>
      <macOS.Image systemName={systemName} size={13} tintColor="#ffffff" />
    </div>
  )
}

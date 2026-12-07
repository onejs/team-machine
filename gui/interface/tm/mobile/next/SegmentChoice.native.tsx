import { style, useSystemScheme } from 'one'
import { Skinned } from 'one/skin'
import { row } from '~/interface/layout'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { NativeChoice } from '~/ui/NativeChoice.ios'
import type { NativeChoiceProps } from '~/interface/tm/nativeChoiceTypes'

// a page's segmented filter: the system control, or on the hardware console a row of keys
// in one recessed channel with the chosen one latched down
export function SegmentChoice(props: NativeChoiceProps) {
  const hardware = useAppSkinId() === 'hardware'
  const ink = useSystemScheme() === 'dark' ? '#e4e4e2' : '#2a2a2a'
  if (!hardware) return <NativeChoice {...props} />
  const { label, options, selection, onSelect } = props
  return (
    <Skinned skin="hardware.keys.well" {...well} role="tablist" aria-label={label}>
      {options.filter((option) => !option.disabled || option.value === selection).map((option) => (
        <HardwareKeycap
          key={option.value}
          aria-label={option.label}
          externalPressed={option.value === selection}
          onClick={() => {
            if (option.value !== selection) onSelect(option.value)
          }}
          style={SEGMENT}
        >
          <span {...segmentLabel} style={{ color: ink }}>{option.label}</span>
        </HardwareKeycap>
      ))}
    </Skinned>
  )
}

const well = style(row, { padding: 3, gap: 4 })
const SEGMENT = { flex: 1, minWidth: 0, width: 'auto', height: 30 } as const
const segmentLabel = style({ fontSize: 13, lineHeight: '16px', fontWeight: '500', whiteSpace: 'nowrap' })

import { style } from 'one'
import * as UI from 'one/ui'
import { memo } from 'react'
import { column, row, singleLine, textSize } from '~/interface/layout'
import { MachineMetricsLine, machineStatusAccessibilityLabel } from './MachineStatusIndicators'

const machineChip = style(row, {
  position: 'relative',
  alignItems: 'center',
  gap: 5,
  paddingLeft: 'var(--c-space-2)',
  paddingRight: 'var(--c-space-2)',
  height: 28,
  borderRadius: 999,
  backgroundColor: 'color-mix(in srgb, var(--color1) 30%, transparent)',
  opacity: { default: 0.68, active: 0.5 },
})
const selectedMachineChip = style(machineChip, { opacity: { default: 1, active: 0.5 } })
// the create sheet's chips: one height, flat until selected
const flatMachineChip = style(machineChip, {
  height: 40,
  justifyContent: 'center',
  paddingLeft: 12,
  paddingRight: 12,
  borderRadius: 9,
  backgroundColor: 'transparent',
  opacity: { default: 1, active: 0.5 },
})
const selectedFlatMachineChip = style(flatMachineChip, {
  backgroundColor: 'rgba(120, 120, 128, 0.2)',
})
const machineChipColumn = style(column, { gap: 1, alignItems: 'flex-start' })
const machineNameLine = style(row, { gap: 6, alignItems: 'baseline' })
const machineName = style(textSize[2], singleLine, {
  fontWeight: '500',
  color: 'var(--color11)',
  letterSpacing: -0.3,
})
const selectedFlatMachineName = style(machineName, { color: 'var(--color12)' })
const machineCountBadge = style(row, {
  position: 'absolute',
  top: -2,
  right: -4,
  minWidth: 14,
  height: 14,
  paddingLeft: 3.5,
  paddingRight: 3.5,
  borderRadius: 999,
  backgroundColor: 'var(--color4)',
  alignItems: 'center',
  justifyContent: 'center',
})
const machineCount = style(textSize[4], {
  fontSize: 9,
  lineHeight: '11px',
  fontWeight: '600',
  color: 'var(--color11)',
  letterSpacing: -0.2,
  fontVariant: 'tabular-nums',
})

export type MachineChipMachine = {
  label: string
  agentCount?: number
  cpuIdlePercent?: number | null
  batteryPercent?: number | null
  memoryAvailableBytes?: number | null
  diskFreeBytes?: number | null
}

// the dashboard's machine row: name, key stats and a badge of agents running there
export const MachineChip = memo(function MachineChip({
  machine,
  selected,
  disabled,
  onPress,
  testId,
  description,
  flat,
}: {
  machine: MachineChipMachine
  selected: boolean
  disabled?: boolean
  onPress: () => void
  testId?: string
  description: string
  flat?: boolean
}) {
  return (
    <UI.Button
      {...(flat ? (selected ? selectedFlatMachineChip : flatMachineChip) : selected ? selectedMachineChip : machineChip)}
      data-testid={testId}
      onClick={disabled ? undefined : onPress}
      aria-disabled={disabled}
      aria-label={[
        machine.agentCount === undefined ? machine.label : `${machine.label}, ${machine.agentCount} sessions`,
        machineStatusAccessibilityLabel(
          machine.cpuIdlePercent ?? null,
          machine.batteryPercent,
          machine.memoryAvailableBytes,
          machine.diskFreeBytes,
        ),
      ].join(', ')}
      aria-description={description}
      aria-selected={selected}
    >
      <div {...machineChipColumn}>
        {flat ? (
          <div {...machineNameLine}>
            <span {...(selected ? selectedFlatMachineName : machineName)}>{machine.label}</span>
            {machine.agentCount === undefined ? null : <span {...machineCount}>{machine.agentCount}</span>}
          </div>
        ) : (
          <span {...machineName}>{machine.label}</span>
        )}
        {machine.cpuIdlePercent === undefined ? null : (
          <MachineMetricsLine
            cpuIdlePercent={machine.cpuIdlePercent}
            batteryPercent={machine.batteryPercent}
            memoryAvailableBytes={machine.memoryAvailableBytes}
            diskFreeBytes={machine.diskFreeBytes}
          />
        )}
      </div>
      {machine.agentCount === undefined || flat ? null : (
        <div {...machineCountBadge}>
          <span {...machineCount}>{machine.agentCount}</span>
        </div>
      )}
    </UI.Button>
  )
})

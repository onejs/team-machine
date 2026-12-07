import { memo } from 'react'
import { HardDrive, MemoryStick } from '~/interface/icons/lucide'
import { MACHINE_IDLE_RED, formatByteCount, formatByteCountShort } from '../overviewModel'
import { style } from 'one'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import type { MachineLaunchNotice } from '~/features/launch/machinePicker'

const admissionText = style(textSize[1], { fontWeight: '500', color: 'var(--color11)' })
const inlineAdmissionText = style(admissionText, singleLine)

export function MachineAdmissionNotice({ notice, inline }: {
  notice: MachineLaunchNotice & { label?: string }
  inline?: boolean
}) {
  return (
    <span
      {...(inline ? inlineAdmissionText : admissionText)}
      role={inline ? undefined : 'status'}
      style={notice.status === 'warn' ? { color: 'var(--orange11)' } : undefined}
    >
      {notice.label ? `${notice.label}: ${notice.reason}` : notice.reason}
    </span>
  )
}

const metricValue = style(textSize.true, singleLine, {
  fontWeight: '600',
  letterSpacing: -0.3,
  fontVariant: 'tabular-nums',
})
const horizontalIndicators = style(column, { gap: 2, alignItems: 'flex-start' })
const verticalIndicators = style(row, { height: 12, gap: 2, alignItems: 'center' })

const machineMetricsLineRow = style(row, { gap: 5, alignItems: 'center' })

const metricItem = style(row, { gap: 1.5, alignItems: 'center' })

const horizontalBatteryIndicatorRow = style(row, { width: 13, height: 6, alignItems: 'center' })

const batteryOutline = style(row, {
  width: 11,
  height: 6,
  borderRadius: 1.5,
  borderWidth: 0.75,
  borderColor: 'var(--color8)',
  padding: 0.6,
  gap: 0.4,
  overflow: 'hidden',
  borderStyle: 'solid',
})

const horizontalBatteryIndicatorBox = style(column, fill, {
  height: '100%',
  borderRadius: 0.5,
  backgroundColor: 'var(--green10)',
})

const batteryTerminal = style(column, {
  width: 1,
  height: 2.5,
  borderRadius: 0.5,
  backgroundColor: 'var(--color8)',
  marginLeft: 0.5,
})

const machineStatusIndicatorsBox = style(column, {
  position: 'relative',
  width: 11,
  height: 3.5,
  borderRadius: 1.5,
  backgroundColor: 'var(--color4)',
  overflow: 'hidden',
})

const machineStatusIndicatorsRow = style(row, { width: 11, height: 3.5, justifyContent: 'space-between' })

const horizontalSaturatedSegment = style(column, { width: 3.4, height: 3.5, backgroundColor: 'var(--red10)' })

const horizontalBusyFill = style(column, {
  position: 'absolute',
  left: 0,
  height: 3.5,
  backgroundColor: 'var(--color11)',
})

const machineStatusIndicatorsColumn = style(column, {
  width: 7,
  height: 12,
  alignItems: 'center',
  justifyContent: 'center',
})

const batteryCap = style(column, {
  width: 2.5,
  height: 1,
  borderRadius: 0.5,
  backgroundColor: 'var(--color8)',
  marginBottom: 1,
})

const batteryBody = style(column, {
  width: 6,
  height: 10,
  borderRadius: 1.5,
  borderWidth: 0.75,
  borderColor: 'var(--color8)',
  padding: 0.6,
  gap: 0.4,
  justifyContent: 'flex-end',
  overflow: 'hidden',
  borderStyle: 'solid',
})

const batterySegment = style(column, fill, {
  width: '100%',
  borderRadius: 0.5,
  backgroundColor: 'var(--green10)',
})

const verticalBusyTrack = style(column, {
  position: 'relative',
  width: 4,
  height: 12,
  borderRadius: 1.5,
  backgroundColor: 'var(--color4)',
  overflow: 'hidden',
})

const verticalSaturatedTrack = style(column, { width: 4, height: 12, justifyContent: 'space-between' })

const verticalSaturatedSegment = style(column, { width: 4, height: 3.4, backgroundColor: 'var(--red10)' })

const verticalBusyFill = style(column, {
  position: 'absolute',
  bottom: 0,
  width: 4,
  backgroundColor: 'var(--color11)',
})

const BATTERY_SEGMENTS = [2, 1, 0] as const

export function machineStatusAccessibilityLabel(
  cpuIdlePercent: number | null,
  batteryPercent?: number | null,
  memoryAvailableBytes?: number | null,
  diskFreeBytes?: number | null
) {
  const memory =
    memoryAvailableBytes == null
      ? 'memory unavailable'
      : `memory ${formatByteCount(memoryAvailableBytes)} available`
  const disk =
    diskFreeBytes == null ? 'disk unavailable' : `disk ${formatByteCount(diskFreeBytes)} free`
  return [
    batteryPercent == null ? 'battery unavailable' : `battery ${batteryPercent} percent`,
    cpuIdlePercent == null ? 'cpu idle unavailable' : `cpu idle ${Math.round(cpuIdlePercent)} percent`,
    memory,
    disk,
  ].join(', ')
}

// a machine chip's second line: battery and load, then free memory and disk
// each as a faint icon over a dense number. a metric that was never sampled
// draws nothing instead of a fabricated value.
export const MachineMetricsLine = memo(function MachineMetricsLine({
  cpuIdlePercent,
  batteryPercent,
  memoryAvailableBytes,
  diskFreeBytes,
  fontSize = 9,
  color = 'var(--color11)',
  iconOpacity = 0.5,
}: {
  cpuIdlePercent: number | null
  batteryPercent?: number | null
  memoryAvailableBytes?: number | null
  diskFreeBytes?: number | null
  fontSize?: number
  color?: string
  iconOpacity?: number
}) {
  const metrics = [
    { Icon: MemoryStick, value: formatByteCountShort(memoryAvailableBytes) },
    { Icon: HardDrive, value: formatByteCountShort(diskFreeBytes) },
  ]
  return (
    <div {...machineMetricsLineRow} style={{ height: fontSize + 3 }}>
      <MachineStatusIndicators
        cpuIdlePercent={cpuIdlePercent}
        batteryPercent={batteryPercent}
        memoryAvailableBytes={memoryAvailableBytes}
        diskFreeBytes={diskFreeBytes}
        orientation="horizontal"
      />
      {metrics.map(({ Icon, value }, index) => value ? (
        <div {...metricItem} key={index}>
          <Icon size={fontSize} color={color} opacity={iconOpacity} />
          <span {...metricValue} style={{ fontSize, lineHeight: `${fontSize + 2}px`, color }}>
            {value}
          </span>
        </div>
      ) : null)}
    </div>
  )
})

const HorizontalBatteryIndicator = memo(function HorizontalBatteryIndicator({
  batteryPercent,
}: {
  batteryPercent?: number | null
}) {
  const batterySegments =
    batteryPercent == null
      ? 0
      : Math.ceil(Math.min(100, Math.max(0, batteryPercent)) / (100 / BATTERY_SEGMENTS.length))
  return (
    <div {...horizontalBatteryIndicatorRow}>
      <div {...batteryOutline}>
        {[...BATTERY_SEGMENTS].reverse().map((segment) => (
          <div
            {...horizontalBatteryIndicatorBox}
            key={segment}
            style={{ opacity: segment < batterySegments ? 1 : 0.12 }}
          />
        ))}
      </div>
      <div {...batteryTerminal} />
    </div>
  )
})

export const MachineStatusIndicators = memo(function MachineStatusIndicators({
  cpuIdlePercent,
  batteryPercent,
  memoryAvailableBytes,
  diskFreeBytes,
  orientation = 'vertical',
}: {
  cpuIdlePercent: number | null
  batteryPercent?: number | null
  memoryAvailableBytes?: number | null
  diskFreeBytes?: number | null
  // horizontal lays the battery and load bar on their sides and stacks them,
  // trading a little height for width so the machine chips pack tighter.
  orientation?: 'vertical' | 'horizontal'
}) {
  // the bar fills with busyness, so its contract is unchanged: a full bar is a
  // hot machine. only a sample under the governor floor earns the red segments.
  const busyFill =
    cpuIdlePercent == null ? 0 : Math.min(1, Math.max(0, 1 - cpuIdlePercent / 100))
  const saturated = cpuIdlePercent != null && cpuIdlePercent < MACHINE_IDLE_RED
  const batterySegments =
    batteryPercent == null
      ? 0
      : Math.ceil(Math.min(100, Math.max(0, batteryPercent)) / (100 / BATTERY_SEGMENTS.length))

  const accessibilityLabel = machineStatusAccessibilityLabel(
    cpuIdlePercent,
    batteryPercent,
    memoryAvailableBytes,
    diskFreeBytes
  )
  if (orientation === 'horizontal') {
    return (
      <div {...horizontalIndicators} role="group" aria-label={accessibilityLabel}>
        <HorizontalBatteryIndicator batteryPercent={batteryPercent} />
        <div {...machineStatusIndicatorsBox}>
          {saturated ? (
            <div {...machineStatusIndicatorsRow}>
              {[0, 1, 2].map((index) => (
                <div {...horizontalSaturatedSegment} key={index} />
              ))}
            </div>
          ) : (
            <div {...horizontalBusyFill} style={{ width: 11 * busyFill }} />
          )}
        </div>
      </div>
    )
  }

  return (
    <div {...verticalIndicators} role="group" aria-label={accessibilityLabel}>
      <div {...machineStatusIndicatorsColumn}>
        <div {...batteryCap} />
        <div {...batteryBody}>
          {BATTERY_SEGMENTS.map((segment) => (
            <div
              {...batterySegment}
              key={segment}
              style={{ opacity: segment < batterySegments ? 1 : 0.12 }}
            />
          ))}
        </div>
      </div>
      <div {...verticalBusyTrack}>
        {saturated ? (
          <div {...verticalSaturatedTrack}>
            {[2, 1, 0].map((index) => (
              <div {...verticalSaturatedSegment} key={index} />
            ))}
          </div>
        ) : (
          <div {...verticalBusyFill} style={{ height: 12 * busyFill }} />
        )}
      </div>
    </div>
  )
})

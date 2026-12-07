import { memo } from 'react'
import type { MachineRow } from '~/features/tm/zeroSchema'
import { machineCpuIdle, MACHINE_IDLE_RED, MACHINE_IDLE_YELLOW } from './overviewModel'

const MUTED = 'var(--color8)'
const YELLOW = 'var(--yellow10)'
const ORANGE = 'var(--orange10)'
const RED = 'var(--red10)'

// filled silhouettes on a 24-unit grid keep the marks legible at 2x and 3x
const BOLT = 'M13 1 4 13h7l-1 10 10-13h-7z'
const PLUG = 'M7.5 1h3v6h-3zM13.5 1h3v6h-3zM4 7h16v4a8 8 0 0 1-6.5 7.86V23h-3v-4.14A8 8 0 0 1 4 11z'
const CPU = 'M5 5h4V2h2v3h2V2h2v3h4v4h3v2h-3v2h3v2h-3v4h-4v3h-2v-3h-2v3H9v-3H5v-4H2v-2h3v-2H2V9h3zM8 8v8h8V8z'
const MEMORY = 'M2 2h20v17h-2v3h-2v-3h-3v3h-2v-3h-2v3H9v-3H6v3H4v-3H2zM4 6v8h4V6zM10 6v8h4V6zM16 6v8h4V6z'

export const MachineStatusIcons = memo(function MachineStatusIcons({
  machine,
  speed,
  remote,
}: {
  machine: Pick<MachineRow, 'cpu_idle_percent' | 'memory_pressure'>
  speed?: 'fast' | 'ultrafast'
  remote: boolean
}) {
  const idle = machineCpuIdle(machine)
  const pressure = machine.memory_pressure
  const cpuColor = idle == null || idle >= MACHINE_IDLE_YELLOW ? MUTED
    : idle < MACHINE_IDLE_RED ? RED
    : idle <= 25 ? ORANGE
    : YELLOW
  const memoryColor = pressure === 'critical' ? RED : pressure === 'warning' ? YELLOW : MUTED
  const label = [
    idle == null ? 'CPU unavailable' : `CPU ${Math.round(100 - idle)} percent busy`,
    pressure ? `memory pressure ${pressure}` : 'memory unavailable',
    speed ? `${speed} mode` : undefined,
    remote ? 'remote execution' : undefined,
  ].filter(Boolean).join(', ')

  return (
    <div role="img" aria-label={label} style={{ display: 'flex', flexShrink: 0, marginInlineStart: 2, marginInlineEnd: 0 }}>
      <svg width={13} height={15} viewBox="4 0 42 48" aria-hidden style={{ display: 'block' }}>
        <path d={BOLT} fill={speed === 'ultrafast' ? RED : speed ? '#eab308' : MUTED} fillOpacity={speed ? 1 : 0.35} />
        <path d={PLUG} transform="translate(0 24)" fill={remote ? 'var(--blue10)' : MUTED} fillOpacity={remote ? 1 : 0.35} />
        <path d={CPU} transform="translate(24 0)" fill={cpuColor} fillOpacity={cpuColor === MUTED ? 0.35 : 1} fillRule="evenodd" />
        <path d={MEMORY} transform="translate(24 24)" fill={memoryColor} fillOpacity={memoryColor === MUTED ? 0.35 : 1} fillRule="evenodd" />
      </svg>
    </div>
  )
})

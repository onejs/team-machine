import { One } from 'one'
import * as UI from 'one/ui'
import type { ComponentProps } from 'react'

declare function __peachCall(op: 'profilerPresentationMarker', milliseconds: number): Promise<Record<string, number | null>> | null

export const PipCrumple = UI.ShaderEffect

export async function measurePipMarker(ms: number) {
  if (!One.Profiler.isActive()) return null
  return __peachCall('profilerPresentationMarker', ms)
}

export { PipPull } from '../../native/PipPullHost/PipPull.swift'

export function PipPoofBlur({ style }: Pick<ComponentProps<typeof UI.Blur>, 'style'>) {
  return <UI.Blur tint="systemUltraThinMaterial" style={style} />
}

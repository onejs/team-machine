import type { ComponentProps } from 'react'

export function PipCrumple({ children }: ComponentProps<typeof import('./PipNativeEffects.ios').PipCrumple>) {
  return children
}

export function PipPull(_props: Parameters<typeof import('./PipNativeEffects.ios').PipPull>[0]) {
  return null
}

export function PipPoofBlur(_props: Parameters<typeof import('./PipNativeEffects.ios').PipPoofBlur>[0]) {
  return null
}

export const measurePipMarker = async (_ms: number) => null

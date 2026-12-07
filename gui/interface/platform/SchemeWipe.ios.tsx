import type { ReactNode } from 'react'
import { defineSkin, SkinProvider } from 'one/skin'
import type { Scheme } from './schemeWipeTiming'

const appearance = {
  light: defineSkin({ name: 'team-machine-light', parts: {} }),
  dark: defineSkin({ name: 'team-machine-dark', parts: {} }),
}

export function useSchemeWipe(scheme: Scheme): [Scheme, ReactNode] {
  // the skin swap captures the native root before react commits the new appearance.
  return [scheme, <SkinProvider skin={appearance[scheme]} />]
}

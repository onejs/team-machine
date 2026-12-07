import type { ReactNode } from 'react'
import type { Scheme } from './schemeWipeTiming'

export function useSchemeWipe(scheme: Scheme): [Scheme, ReactNode] {
  return [scheme, null]
}

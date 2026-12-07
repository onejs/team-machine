// web/desktop: OTA is handled by the server (always serves the latest SPA/bundle).
// The native implementation is in ota-update-notification.native.tsx.
import type { ReactNode } from 'react'
import type { RunOtaCheckOutcome } from './ota-update-orchestrator'

// returns null on web — there's no OTA sheet (the page reload IS the update). Match
// the native signature (ReactNode) so _layout renders it the same way everywhere.
export function useOtaUpdateNotification(): ReactNode {
  return null
}

export function useOtaWhatsNewOpen(): boolean {
  return false
}

// there is no One.Updates OTA on web — the page reload IS the update. Match the
// native signature so the Settings button compiles everywhere.
export async function triggerOtaCheck(_opts?: { manual?: boolean }): Promise<RunOtaCheckOutcome> {
  return 'skipped-disabled'
}

export type OtaUpdateState = 'none' | 'available' | 'updating'

export function useOtaUpdateState(): OtaUpdateState {
  return 'none'
}

export async function openOtaChangelog(): Promise<'shown' | 'empty' | 'error'> {
  return 'empty'
}

export async function presentOtaChangelog(): Promise<void> {}

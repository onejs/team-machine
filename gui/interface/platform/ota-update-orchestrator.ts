// Pure orchestration for the OTA check and apply flow, dep-injected so it
// unit-tests without One.Updates or react-native.
//
// The automatic check on launch and foreground only reports that an update is
// available; the home logo shows a dot and its menu offers Update and Reload.
// Only an explicit tap downloads and reloads. Nothing is fetched in the
// background because a staged update would apply on the next cold launch, and on
// a Bun build that swaps the compiled engine for Hermes without the user asking.

export type OtaCheckResult = { readonly isAvailable: boolean }

export interface RunOtaCheckDeps {
  readonly isEnabled: boolean
  readonly checkForUpdate: () => Promise<OtaCheckResult>
  // present for an explicit tap: download what the check found and reload into it
  readonly applyUpdate?: () => Promise<'staged' | void>
  readonly logError?: (err: unknown) => void
}

export type RunOtaCheckOutcome = 'skipped-disabled' | 'no-update' | 'available' | 'updating' | 'staged' | 'error'

// status line for the Settings "Check for updates" tap, which always answers
export function otaOutcomeMessage(outcome: RunOtaCheckOutcome): string {
  switch (outcome) {
    case 'skipped-disabled':
      return 'Updates aren’t enabled in this build.'
    case 'no-update':
      return 'You’re on the latest version.'
    case 'available':
      return 'An update is ready in the logo menu.'
    case 'updating':
      return 'Updating…'
    case 'staged':
      return 'Update downloaded. Close and reopen Team Machine.'
    case 'error':
      return 'Couldn’t check for updates. Try again.'
  }
}

export async function runOtaCheck(deps: RunOtaCheckDeps): Promise<RunOtaCheckOutcome> {
  if (!deps.isEnabled) return 'skipped-disabled'
  try {
    const check = await deps.checkForUpdate()
    if (!check.isAvailable) return 'no-update'
    if (!deps.applyUpdate) return 'available'
    return (await deps.applyUpdate()) === 'staged' ? 'staged' : 'updating'
  } catch (err) {
    deps.logError?.(err)
    return 'error'
  }
}

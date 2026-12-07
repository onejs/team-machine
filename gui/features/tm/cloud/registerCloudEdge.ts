// the seam that turns a QR anchor + an active enrollment into the registered
// pinned Zero resolver — i.e. the single place where the edge is switched ON.
//
// cloudZeroTarget refuses to operate the edge unless a pinned resolver is
// registered, and assembleCloudTarget refuses to build a target that is not fully
// anchored to the physical QR. Wiring them here means there is exactly ONE way the
// edge can become active, and it necessarily went through both gates.
//
// Error shape is deliberate. assembleCloudTarget THROWS a described refusal, and
// prepareCloudZeroConnection already catches a throwing resolver, records
// `cloud.zero.fail_closed` with the message, and returns null. So a refusal fails
// closed AND says why, which is strictly better than swallowing it into a bare
// null here. The one case that is genuinely "no edge yet" rather than a refusal —
// not paired, or not enrolled — returns null, which the same code path reports as
// `cloud.zero.unavailable`.

import type { DeviceKeyStore } from '../encryption/deviceKeyStoreContract'
import type { EncryptionEnrollmentStatusV1 } from '../encryption/protocol'
import { assembleBrowserCloudTarget, assembleCloudTarget, type CloudAnchorSource } from './cloudTargetAssembly'
import { registerPinnedCloudZeroResolver, type PinnedCloudZeroTarget } from './cloudZeroTarget'

export type CloudEdgeInputs = {
  readonly anchor: CloudAnchorSource
  readonly status: EncryptionEnrollmentStatusV1
  readonly store: DeviceKeyStore
  readonly auth?: string
  readonly credentials?: RequestCredentials
}

// Register the pinned resolver backed by QR-anchored assembly. Returns an
// unregister function; calling it revokes the resolver, which cloudZeroTarget
// treats as "the edge must not operate" and notifies its listeners about, so a
// sign-out or unpair takes the edge down rather than leaving it live.
export function registerAssembledCloudEdge(
  load: () => Promise<CloudEdgeInputs | null>
): () => void {
  return registerPinnedCloudZeroResolver(async (): Promise<PinnedCloudZeroTarget | null> => {
    const inputs = await load()
    // not paired or not enrolled yet: no edge, stay on the daemon path. This is
    // absence, not refusal, so it must not look like a security failure.
    if (!inputs) return null
    // any refusal throws here by design; see the note above.
    return inputs.auth
      ? assembleCloudTarget({ ...inputs, auth: inputs.auth }).target
      : assembleBrowserCloudTarget(inputs).target
  })
}

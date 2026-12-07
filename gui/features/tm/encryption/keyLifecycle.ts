// NOTHING IN PRODUCTION CALLS THIS FILE. Every export here is reachable only
// from `enrollment.test.ts`. The state machine is complete and correct, and it
// is also entirely unwired, so its existence is not evidence that device-key
// rotation works — rotating a key today strands the device.
//
// The blocker is upstream and is not in this file: the cloud enrollment registry
// never advances `agentbus_network_epoch` and refuses to wrap a content key for
// an enrollment that is not `pending`, so a device that has already acknowledged
// an epoch cannot be issued another one. See the warning at the top of
// `plans/enrolled-phone-stays-enrolled.md`.

import type { DeviceKeyRotationStateV1, X25519RecipientV1 } from "./protocol";

export function createDeviceKeyRotation(options: {
  readonly networkID: string;
  readonly deviceID: string;
  readonly predecessorKeyFingerprint: string;
  readonly successor: X25519RecipientV1;
  readonly retainedEpochs: readonly number[];
}): DeviceKeyRotationStateV1 {
  if (!options.networkID || !options.deviceID || !options.predecessorKeyFingerprint) {
    throw new Error("rotation identity is incomplete");
  }
  if (options.predecessorKeyFingerprint === options.successor.key_fingerprint) {
    throw new Error("rotation successor must use a new key");
  }
  const retainedEpochs = normalizeEpochs(options.retainedEpochs);
  if (retainedEpochs.length === 0) throw new Error("rotation must retain at least one epoch");
  return {
    version: 1,
    network_id: options.networkID,
    recipient_device_id: options.deviceID,
    predecessor_key_fingerprint: options.predecessorKeyFingerprint,
    successor: options.successor,
    retained_epochs: retainedEpochs,
    successor_acknowledged_epochs: [],
    phase: "enrolling-successor",
  };
}

export function acknowledgeRotationEpoch(
  state: DeviceKeyRotationStateV1,
  epoch: number,
): DeviceKeyRotationStateV1 {
  if (state.phase !== "enrolling-successor" && state.phase !== "successor-active") {
    throw new Error("rotation no longer accepts successor acknowledgements");
  }
  if (!state.retained_epochs.includes(epoch)) {
    throw new Error(`epoch ${epoch} is outside the rotation retention set`);
  }
  const successorAcknowledgedEpochs = normalizeEpochs([
    ...state.successor_acknowledged_epochs,
    epoch,
  ]);
  const complete = state.retained_epochs.every((retained) =>
    successorAcknowledgedEpochs.includes(retained),
  );
  return {
    ...state,
    successor_acknowledged_epochs: successorAcknowledgedEpochs,
    phase: complete ? "successor-active" : "enrolling-successor",
  };
}

export function beginPredecessorRetirement(
  state: DeviceKeyRotationStateV1,
): DeviceKeyRotationStateV1 {
  if (state.phase !== "successor-active") {
    throw new Error("cannot retire predecessor before successor has every retained epoch");
  }
  return { ...state, phase: "retiring-predecessor" };
}

export function completePredecessorRetirement(
  state: DeviceKeyRotationStateV1,
): DeviceKeyRotationStateV1 {
  if (state.phase !== "retiring-predecessor") {
    throw new Error("predecessor retirement has not begun");
  }
  return { ...state, phase: "complete" };
}

function normalizeEpochs(epochs: readonly number[]): number[] {
  const unique = new Set<number>();
  for (const epoch of epochs) {
    if (!Number.isSafeInteger(epoch) || epoch <= 0) throw new Error("invalid key epoch");
    unique.add(epoch);
  }
  return [...unique].sort((left, right) => left - right);
}

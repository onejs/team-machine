import type { CloudSessionRouteDescriptorV1 } from "./controlProtocol";
import { verifyPinnedMachineRoute } from "./machineTrust";

/**
 * A machine X25519 public key that has been checked against the fingerprint
 * pinned at pairing time.
 *
 * This is deliberately NOT a class with a private constructor. TypeScript's
 * `private` is erased at runtime, so a class is forgeable three ways:
 * `Reflect.construct` invokes the constructor directly, `Object.create` on the
 * prototype yields an `instanceof` object, and a key held in a normal field is
 * an own property that can be read or replaced. All three defeat a check that
 * only inspects the object.
 *
 * Instead the verified bytes live in a module-private `WeakMap` that nothing
 * outside this file can reach, and there is no exported constructor at all.
 * Reading the key goes through `pinnedMachineKeyBytes`, which throws for any
 * object it did not itself register. A forged handle is therefore not merely
 * ill-typed, it fails at the point of use.
 *
 * Why it matters: the device receives `machine_public_key` inside a route
 * descriptor delivered by the edge, and this lane assumes the edge is hostile.
 * A hostile edge able to substitute a valid keypair of its own derives the same
 * proof key and the same stream keys, and reads every terminal stream and bulk
 * pull in the clear.
 */
declare const pinnedBrand: unique symbol;

export type PinnedMachineKey = {
  readonly machineID: string;
  /** Compile-time brand. The runtime guarantee is the registry below. */
  readonly [pinnedBrand]: true;
};

const verifiedKeys = new WeakMap<object, Uint8Array>();

/**
 * @param route the descriptor as received, edge-delivered and untrusted
 * @param pinned the pairing-pinned record from device secure storage
 */
export function verifyPinnedMachineKey<
  Route extends Pick<
    CloudSessionRouteDescriptorV1,
    "machine_id" | "machine_public_key" | "encryption_key_fingerprint"
  >,
>(options: {
  readonly route: Route;
  readonly pinned: unknown;
}): PinnedMachineKey {
  // returns the key decoded from the PINNED record rather than the route's
  // copy, so a route field never reaches the DH even if the equality check
  // inside verifyPinnedMachineRoute were ever weakened.
  const key = verifyPinnedMachineRoute(options.route, options.pinned);
  const handle = Object.freeze({ machineID: options.route.machine_id }) as PinnedMachineKey;
  verifiedKeys.set(handle, key.slice());
  return handle;
}

/**
 * The verified key bytes. Throws unless the handle came from
 * `verifyPinnedMachineKey`, which is what makes forgery fail at use rather than
 * silently deriving an attacker-controlled shared secret.
 */
export function pinnedMachineKeyBytes(key: PinnedMachineKey): Uint8Array {
  const bytes = verifiedKeys.get(key);
  if (!bytes) throw new Error("machine key did not come from pinned pairing verification");
  // copied, so a caller cannot mutate the registered key and change a later DH.
  return bytes.slice();
}

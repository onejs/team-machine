// types for the native surface gate.

/** Absolute path to gui/ota-native-surface.json. */
export const LOCK_PATH: string

/**
 * The current runtime's local native sources, native lookups, and native dependencies,
 * plus a short sha256 over them.
 */
export function nativeSurface(): Promise<{ entries: string[]; fingerprint: string }>

/** One runtime version parsed out of native-updates.ts. Throws if absent. */
export function readRuntimeVersion(): string

/**
 * Throws when the native surface moved without a runtime-version bump, or when
 * the lock is stale relative to the config. Call before publishing an OTA.
 */
export function assertNativeSurfaceMatchesRuntime(): Promise<void>

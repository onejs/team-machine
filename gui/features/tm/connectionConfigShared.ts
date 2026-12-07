// `token` is the daemon's bearer credential; `pin` is the Cloudflare-tunnel
// proxy PIN (a short numeric code typed on the phone). They gate different
// layers, so both can be set at once (a tunnel URL + PIN, with the daemon behind
// it having no token) or independently.
export type StoredConnection = { baseUrl?: string; token?: string; pin?: string }

export interface ConnectionConfigDriver {
  getBaseUrl(): string | null
  getToken(): string | null
  getPin(): string | null
  // resolves once the saved endpoint is durable, for a caller about to reload.
  save(config: StoredConnection): void | Promise<void>
  // the full multi-endpoint profile (local candidates + token, tunnel + pin) as
  // an opaque JSON string, persisted alongside the active endpoint so the app can
  // re-resolve "home → local, away → tunnel" on every launch / failover. saving
  // the active endpoint (`save`) never touches this — it's set only on a fresh
  // pairing. null clears it.
  getProfile(): string | null
  setProfile(json: string | null): void
  // preload async stores into the sync cache before the first TeamMachineClient.
  // web resolves immediately; native awaits Keychain.
  hydrate(): Promise<void>
  isHydrated(): boolean
}

export const STORAGE_URL_KEY = 'agentbus:url'
export const STORAGE_TOKEN_KEY = 'agentbus:token'
export const STORAGE_PIN_KEY = 'agentbus:pin'
export const STORAGE_PROFILE_KEY = 'agentbus:profile'

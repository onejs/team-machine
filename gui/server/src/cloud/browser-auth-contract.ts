// Small, runtime-independent security contracts shared by the Worker and its
// behavioral tests. Keeping these decisions pure makes replay/CSRF/fail-closed
// regressions testable without a fake Cloudflare runtime.

export function exactSameOrigin(requestOrigin: string | null, targetOrigin: string): boolean {
  return requestOrigin !== null && requestOrigin === targetOrigin
}

export function formatBrowserSessionCookie(name: string, token: string, maxAge: number): string {
  return `${name}=${token}; Path=/; Max-Age=${maxAge}; Secure; HttpOnly; SameSite=Strict`
}

export function singleUseClaimAccepted(affectedRows: number, expiresAtMs: number, nowMs: number): boolean {
  return affectedRows === 1 && expiresAtMs > nowMs
}

export function browserEnrollmentLifecycleRouteAllowed(input: {
  readonly method: string
  readonly pathname: string
  readonly requestID: string
  readonly keyFingerprint: string | undefined
  readonly recipientKeyFingerprint: string | undefined
}): boolean {
  if (!input.keyFingerprint || input.recipientKeyFingerprint !== input.keyFingerprint) return false
  const parts = input.pathname.split("/").filter(Boolean)
  if (parts.length < 4 || parts[1] !== "encryption" || parts[2] !== "enrollments" || parts[3] !== input.requestID) return false
  if (parts.length === 4) return input.method === "GET"
  if (parts[4] === "wraps" && parts.length === 6) return input.method === "GET"
  return parts.length === 5 && parts[4] === "ack" && input.method === "POST"
}

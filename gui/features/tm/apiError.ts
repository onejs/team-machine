export class TeamMachineHttpError extends Error {
  constructor(
    readonly status: number,
    detail: string,
    readonly body: unknown
  ) {
    super(`${status} ${detail}`)
  }
}

// the daemon returns two error shapes. an ordinary handler sends
// {"error": "some message"}; a fleet/federation failure sends the richer
// {"version":1,"error":{"code","message","data"}} envelope that ApiError's
// IntoResponse re-encodes from FLEET_ERROR_BODY_PREFIX (src/serve.rs).
// reading `body.error` alone renders the second shape as "[object Object]",
// which is how a real cause ("session not found: a2796") reached the user as
// an unreadable blob. every REST caller funnels through here, so both shapes
// are decoded once, in this one place.
export function apiErrorDetail(body: unknown): string {
  if (typeof body !== 'object' || body === null) return ''
  const { error, message } = body as { error?: unknown; message?: unknown }
  // how a daemon older than the app answers a route it does not have
  if (typeof error === 'string' && error.startsWith('route authorization policy is missing')) return 'Update Team Machine on your Mac to use this.'
  if (typeof error === 'string' && error) return error
  if (typeof error === 'object' && error !== null) {
    const { message: fleetMessage, code } = error as { message?: unknown; code?: unknown }
    if (typeof fleetMessage === 'string' && fleetMessage) return fleetMessage
    if (typeof code === 'string' && code) return code
  }
  if (typeof message === 'string' && message) return message
  return ''
}

// Who raised an alert, rendered the same way on web, desktop and mobile.
//
// The daemon stamps the origin at the machine the alert came from (see
// `stamp_origin` in src/commands/alert.rs) precisely so every client can name
// the sender without a lookup. Mirrors `AlertRequest::origin` in Rust — keep
// the two in step.

export type AlertOriginFields = {
  readonly session_id?: string | null
  readonly session_label?: string | null
  readonly machine?: string | null
}

/**
 * "cloud-pull-fix (p12113) on alder-24" — whatever of the origin is known.
 * `undefined` only when nothing at all identifies the sender, which is the one
 * case where a client has nothing to show.
 */
export function alertOrigin(alert: AlertOriginFields): string | undefined {
  const id = alert.session_id ?? undefined
  const label = alert.session_label ?? undefined
  const machine = alert.machine ?? undefined

  // an unlabeled session falls back to its id rather than printing it twice
  const session = label && id && label !== id ? `${label} (${id})` : (label ?? id)

  if (session && machine) return `${session} on ${machine}`
  return session ?? machine
}

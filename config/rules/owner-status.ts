import { defineRule } from 'team-machine'
// who receives the owner's standing status notes. the daemon passes the live
// sessions that survive its internal exclusions and reads back the session ids
// to deliver to. at launch it asks about the launching session alone, as a
// candidate with an empty id, before the session exists.
export type OwnerStatusSession = {
  id: string
  slug: string | null
  machine: string | null
  provider: string
  model: string | null
  cwd: string
  scope: string
  parent: string | null
  agent: string | null
  permissions: string | null
}

export type OwnerStatusState = { sessions: OwnerStatusSession[] }

export function decideOwnerStatus(state: OwnerStatusState) {
  return { recipients: state.sessions.map((session) => session.id) }
}

export default defineRule<'owner-status'>((ctx) => decideOwnerStatus(ctx.state as OwnerStatusState))

import type { ExpressionBuilder } from 'limesync/zero'
import { markSingularQuery, zql } from '../queryBuilder'
import type { SessionRow, TeamMachineSchema } from '../../zeroSchema'

// live worker/coordinator list — replaces the old REST poll of GET /api/sessions.
// orderBy(last_state_change_ms) keeps the most-recently-active sessions at the top,
// matching the sidebar render order.
//
// kind != 'summarizer' drops the summarizer sidecars the daemon projects into Zero
// (it writes EVERY live SessionRecord, summarizers included; they outnumber workers
// ~4:1). This is THE read source, so filtering here is the single choke point that
// keeps sidecars out of overview/sidebar/tabs/participants. Filtering at the query
// also means Zero never syncs those rows to the client at all (a real bandwidth win).
//
// live and exited rows use independent windows. a shared limit lets newer exited
// history displace an old-but-live parent, which turns every child beneath it into
// a detached root and loses the parent's canonical project grouping.
const RECENT_EXITED_WINDOW_MS = 24 * 60 * 60 * 1000
const HOUR_MS = 60 * 60 * 1000

// "not exited" as two ranges instead of `!=`. the daemon keeps every exited
// session row (tens of thousands), and SQLite never uses an index for `!=`, so
// that form scanned the whole history on every pull that touched a session.
// the ranges read only live rows through the (state, last_state_change_ms)
// index. the result is the same rows: state is a non-null string.
const notExited = ({ cmp, or }: ExpressionBuilder<'session', TeamMachineSchema>) =>
  or(cmp('state', '<', 'exited'), cmp('state', '>', 'exited'))

export const sessions = () =>
  zql.session
    .where('kind', '!=', 'summarizer')
    .where(notExited)
    .orderBy('last_state_change_ms', 'desc')
    .limit(4_096)

// the window is computed from an hour-quantized `now`, not a required query
// argument. older app bundles call no-arg synced queries, and quantization keeps
// the client and server AST stable for an hour at a time.
export const recentExitedSessions = () => {
  const recentExitedSinceMs = Math.floor(Date.now() / HOUR_MS) * HOUR_MS - RECENT_EXITED_WINDOW_MS
  return zql.session
    .where('kind', '!=', 'summarizer')
    .where('state', 'exited')
    .where('last_state_change_ms', '>=', recentExitedSinceMs)
    .orderBy('last_state_change_ms', 'desc')
    .limit(40)
}

// windowed-detail roster reads for native session discovery. same predicates,
// windows and limits as the full session lists above, so roster and lists agree
// on membership; the metadata blob carries the display shape with the hot
// detail columns (activity_status, last_action, runner_schema, launch_receipt, agent_commands)
// nulled. changing details stay on the selected/visible-row point queries
// (sessionById). every app platform reads the roster; the full lists stay
// registered for older bundles.
//
// no fleet standing queries for the roster: peer and fleet replicas arrive as
// session records through the daemon's session upsert, which derives the
// roster row, so a second standing materialization would only bill the
// fleet-wide changefeed for rows already projected.
const rosterNotExited = ({ cmp, or }: ExpressionBuilder<'session_roster', TeamMachineSchema>) =>
  or(cmp('state', '<', 'exited'), cmp('state', '>', 'exited'))

export const mobileSessionRoster = () =>
  zql.session_roster
    .where('kind', '!=', 'summarizer')
    .where(rosterNotExited)
    .orderBy('last_state_change_ms', 'desc')
    .limit(4_096)

export const mobileRecentExitedSessionRoster = () => {
  const recentExitedSinceMs = Math.floor(Date.now() / HOUR_MS) * HOUR_MS - RECENT_EXITED_WINDOW_MS
  return zql.session_roster
    .where('kind', '!=', 'summarizer')
    .where('state', 'exited')
    .where('last_state_change_ms', '>=', recentExitedSinceMs)
    .orderBy('last_state_change_ms', 'desc')
    .limit(40)
}

// parked agents' exited rows with no time window: the daemon retains the
// latest session per parked agent past the 24h prune, and the board keeps it
// dimmed in place with resume instead of dropping it into recently closed.
export const mobileParkedSessionRoster = (props: { agents: string[] }) =>
  zql.session_roster
    .where('kind', '!=', 'summarizer')
    .where('state', 'exited')
    .where('agent', 'IN', props.agents)
    .orderBy('last_state_change_ms', 'desc')
    .limit(40)

// the two lifecycle queries update independently in React. during a live-to-exited
// transition, one render can still hold the old live row while the exited query
// already has the replacement. choose the newest canonical lifecycle row before
// any list consumes the collection; on an equal transition timestamp, the exited
// copy wins because it is applied second.
export function mergeSessionQueryRows(
  liveRows: readonly SessionRow[],
  recentExitedRows: readonly SessionRow[],
): SessionRow[] {
  const byId = new Map<string, SessionRow>()
  for (const row of liveRows) byId.set(row.id, row)
  for (const row of recentExitedRows) {
    const current = byId.get(row.id)
    if (!current || sessionRowRecency(row) >= sessionRowRecency(current)) {
      byId.set(row.id, row)
    }
  }
  return Array.from(byId.values()).sort(
    (left, right) =>
      sessionRowRecency(right) - sessionRowRecency(left) ||
      left.id.localeCompare(right.id),
  )
}

function sessionRowRecency(row: SessionRow): number {
  return Number(row.last_state_change_ms || row.exited_at_ms || row.started_at_ms || 0)
}

// single session by id, used by the stage when we drill into a specific row.
export const sessionById = (props: { id: string }) => zql.session.where('id', props.id).one()
markSingularQuery(sessionById)

// the run a respawn retired in favour of `successor_id`
export const sessionBySuccessor = (props: { successor_id: string }) =>
  zql.session.where('successor_id', props.successor_id).one()
markSingularQuery(sessionBySuccessor)

export const activeWaitsBySession = (props: { sessionId: string }) =>
  zql.session_wait.where('session_id', props.sessionId).orderBy('started_at_ms', 'desc')

// Headless fleet-reader windows. Live rows cannot compete with exited history
// for one global limit, so sync them separately and merge in the sidecar.
export const fleetSessions = () =>
  zql.session
    .where(notExited)
    .orderBy('last_state_change_ms', 'desc')
    .limit(4_096)

export const fleetRecentExitedSessions = () => {
  const recentExitedSinceMs = Math.floor(Date.now() / HOUR_MS) * HOUR_MS - RECENT_EXITED_WINDOW_MS
  return zql.session
    .where('state', 'exited')
    .where('last_state_change_ms', '>=', recentExitedSinceMs)
    .orderBy('last_state_change_ms', 'desc')
    .limit(512)
}

import { queries } from 'limesync:app/server'

// A machine writer STANDS these queries up as materialized views and republishes
// them into the fleet interface on every writer tick. That tick is one second
// when idle, on every machine, forever, so anything listed here costs continuous
// changefeed maintenance fleet-wide whether or not a human ever asks for it.
// Only put a query here if the fleet interface needs it to answer its cheapest,
// most frequent requests without a round trip:
//   /v1/fleet.resolve  reads sessions only
//   /v1/fleet.snapshot reads machines, sessions, projects, worktrees, routes
// Anything a caller can get from the machine that owns it belongs on the
// owner-answered route instead.
//
// A route-only writer serves the fleet interface to local callers alone, so it
// holds these views only while those requests arrive (`createFleetViewHold`).
// It does not stand up `loops`, which only the fleet loop runner reads.
export const MACHINE_WRITER_FLEET_STANDING_QUERIES = Object.freeze({
  machines: Object.freeze({
    name: 'machine.fleetMachines',
    query: queries.machine.fleetMachines,
  }),
  storage: Object.freeze({
    name: 'machine.machineStorage',
    query: queries.machine.machineStorage,
  }),
  sessions: Object.freeze({
    name: 'session.fleetSessions',
    query: queries.session.fleetSessions,
  }),
  // Exited sessions are merged into `sessions` for the interface, so this also
  // backs /v1/fleet.resolve. Dropping it would silently remove the ability to
  // target a recently-exited session by name, so it stays standing.
  recentSessions: Object.freeze({
    name: 'session.fleetRecentExitedSessions',
    query: queries.session.fleetRecentExitedSessions,
  }),
  projects: Object.freeze({
    name: 'project.fleetProjects',
    query: queries.project.fleetProjects,
  }),
  worktrees: Object.freeze({
    name: 'worktree.fleetWorktrees',
    query: queries.worktree.fleetWorktrees,
  }),
  routes: Object.freeze({
    name: 'cloudMachineRoute.fleetMachineRoutes',
    query: queries.cloudMachineRoute.fleetMachineRoutes,
  }),
  cursors: Object.freeze({
    name: 'cloudSourceCursor.fleetSourceCursors',
    query: queries.cloudSourceCursor.fleetSourceCursors,
  }),
  loops: Object.freeze({
    name: 'fleetLoop.fleetLoops',
    query: queries.fleetLoop.fleetLoops,
  }),
})

// A machine writer already reads the bounded fleet tables above. These point
// queries expose only keyed subsets of those same rows to the capability
// control plane, without granting unrelated device queries.
export const MACHINE_WRITER_FLEET_POINT_QUERIES = Object.freeze({
  accounts: Object.freeze({
    name: 'machine.machineAccounts',
    query: queries.machine.machineAccounts,
  }),
  projectGitOverviews: Object.freeze({
    name: 'project.projectGitOverviews',
    query: queries.project.projectGitOverviews,
  }),
  route: Object.freeze({
    name: 'cloudMachineRoute.cloudMachineRouteById',
    query: queries.cloudMachineRoute.cloudMachineRouteById,
  }),
  project: Object.freeze({
    name: 'project.projectById',
    query: queries.project.projectById,
  }),
  session: Object.freeze({
    name: 'session.sessionById',
    query: queries.session.sessionById,
  }),
  worktree: Object.freeze({
    name: 'worktree.worktreeById',
    query: queries.worktree.worktreeById,
  }),
})

// the fleet task store: every machine writer reads and writes the shared task rows.
export const MACHINE_WRITER_TASK_QUERIES = Object.freeze({
  page: Object.freeze({
    name: 'fleetTask.fleetTasksPage',
    query: queries.fleetTask.fleetTasksPage,
  }),
  byId: Object.freeze({
    name: 'fleetTask.fleetTaskById',
    query: queries.fleetTask.fleetTaskById,
  }),
})

// The edge authorization allowlist. It is deliberately the union of everything
// above, derived rather than written out, so authorizing a query and reading it
// cannot drift apart. Whether a query is STANDING or ON DEMAND is a cost
// decision; whether it is authorized is an access decision. Keeping both facts
// in this one registry is what stops the two from diverging, which is the bug
// f4428d6ed was written to prevent.
export const MACHINE_WRITER_FLEET_QUERY_NAMES = Object.freeze([
  ...Object.values(MACHINE_WRITER_FLEET_STANDING_QUERIES).map(({ name }) => name),
  ...Object.values(MACHINE_WRITER_FLEET_POINT_QUERIES).map(({ name }) => name),
  ...Object.values(MACHINE_WRITER_TASK_QUERIES).map(({ name }) => name),
])

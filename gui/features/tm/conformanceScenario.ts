import { envValue } from './env'
import { buildFixtureRows, fixtureSessionScale, type FixtureRows } from './fixtureRows'
import * as FIXTURE_MOCK from './mock'
import manifest from './fixtures/checkpoint-manifest.json'
import { CONFORMANCE_COMMAND_SCHEME } from './fixtures/conformanceCommandLink'
import type { InboxItemRow, LocalServerRow, ShareItemRow, SiteRow, TaskRow } from './zeroSchema'
import type { ZeroReadState } from './zero/zeroReadState'

export type ConformanceScenarioId = string

const CONFORMANCE_COMMAND_LINK_PREFIX = `${CONFORMANCE_COMMAND_SCHEME}://conformance-command/`

export function conformanceCommandLink(command: string): string {
  if (!command || command !== command.trim()) {
    throw new Error('Team Machine conformance command links require a non-empty trimmed command')
  }
  return `${CONFORMANCE_COMMAND_LINK_PREFIX}${command}`
}

export function conformanceCommandFromLink(url: string): string | undefined {
  if (!url.startsWith(CONFORMANCE_COMMAND_LINK_PREFIX)) return undefined
  const command = url.slice(CONFORMANCE_COMMAND_LINK_PREFIX.length)
  return command || undefined
}

const CORE_CONFORMANCE_SCENARIO_IDS: readonly ConformanceScenarioId[] = [
  'core',
  'core-loading',
  'core-empty',
  'core-populated',
  'core-error',
]

export const CONFORMANCE_SCENARIO_IDS: readonly ConformanceScenarioId[] = [
  ...CORE_CONFORMANCE_SCENARIO_IDS,
  ...manifest.entries.flatMap((entry) =>
    entry.states.flatMap((state) => state.checkpoints
      .filter((checkpoint) => checkpoint.recipe.kind === 'automated')
      .map((checkpoint) => checkpoint.scenarioId)),
  ),
]

export type ConformanceScriptedResponse =
  | { readonly status: 'loading' }
  | { readonly status: 'success'; readonly payload: unknown }
  | { readonly status: 'error'; readonly message: string }

export type ConformanceScenarioScripts = {
  readonly tasks: Readonly<Record<string, ConformanceScriptedResponse>>
  readonly inbox: Readonly<Record<string, ConformanceScriptedResponse>>
  readonly share: Readonly<Record<string, ConformanceScriptedResponse>>
  readonly terminal: Readonly<Record<string, ConformanceScriptedResponse>>
  readonly settings: Readonly<Record<string, ConformanceScriptedResponse>>
}

export type ConformanceCoreFixture = {
  readonly status: 'loading' | 'empty' | 'populated' | 'error'
  readonly sessionsRead: ZeroReadState
  readonly rows: FixtureRows
  readonly model: 'fixture' | 'empty'
  readonly error?: string
}

export type ConformanceScenario = {
  readonly id: ConformanceScenarioId
  readonly nowMs: number
  readonly core: ConformanceCoreFixture
  readonly scripts: ConformanceScenarioScripts
  readonly drive?: ConformanceDriveState
}

export type ConformanceDriveState = {
  readonly catalogId: string
  readonly stateId: string
  readonly checkpointId: string
  readonly checkpointLabel: string
  readonly scenarioState: string
  readonly route: string
  readonly surfaceSelector: string
  readonly semanticAssertions: readonly string[]
  readonly endpointIds: readonly string[]
}

let consumedRenderFailureScenarioId: string | undefined

export function consumeConformanceRenderFailure(scenario: ConformanceScenario | null): boolean {
  if (scenario?.drive?.catalogId !== 'B10') return false
  if (consumedRenderFailureScenarioId === scenario.id) return false
  consumedRenderFailureScenarioId = scenario.id
  return true
}

export type ConformanceScenarioController = {
  readonly getScenario: () => ConformanceScenario | null
  readonly setScenario: (id: string) => void
  readonly subscribe: (listener: () => void) => () => void
}

const EMPTY_SCRIPTED_RESPONSES: Readonly<Record<string, ConformanceScriptedResponse>> =
  Object.freeze({})
const EMPTY_SCRIPTS: ConformanceScenarioScripts = Object.freeze({
  tasks: EMPTY_SCRIPTED_RESPONSES,
  inbox: EMPTY_SCRIPTED_RESPONSES,
  share: EMPTY_SCRIPTED_RESPONSES,
  terminal: EMPTY_SCRIPTED_RESPONSES,
  settings: EMPTY_SCRIPTED_RESPONSES,
})

const FIXTURE_TASKS: readonly TaskRow[] = [{
  id: 'conformance-task',
  machine_id: 'studio',
  project: 'team-machine',
  title: 'Complete mobile conformance',
  status: 'in_progress',
  body: 'Exercise the deterministic native and rnx drive surface.',
  active_form: 'Capturing significant checkpoints',
  assignees: ['s-codex'],
  labels: ['mobile', 'conformance'],
  priority: 3,
  parent_id: null,
  blocked_by: [],
  placement: null,
  backend: 'file',
  claimed_by: 's-codex',
  claimed_at: FIXTURE_MOCK.FIXTURE_NOW_MS - 60_000,
  sessions: ['s-codex'],
  commits: ['0123456789abcdef'],
  recovery_ref: null,
  evidence: { summary: 'Deterministic fixture evidence' },
  links: [],
  extra: {},
  created_at: FIXTURE_MOCK.FIXTURE_NOW_MS - 3_600_000,
  updated_at: FIXTURE_MOCK.FIXTURE_NOW_MS - 60_000,
}, {
  id: 'conformance-task-child',
  machine_id: 'studio',
  project: 'team-machine',
  title: 'Verify native and rnx endpoints',
  status: 'open',
  body: 'Retain the route anchor while the list changes.',
  active_form: null,
  assignees: [],
  labels: ['conformance'],
  priority: 2,
  parent_id: 'conformance-task',
  blocked_by: [],
  placement: null,
  backend: 'file',
  claimed_by: null,
  claimed_at: null,
  sessions: [],
  commits: [],
  recovery_ref: null,
  evidence: {},
  links: [],
  extra: {},
  created_at: FIXTURE_MOCK.FIXTURE_NOW_MS - 3_000_000,
  updated_at: FIXTURE_MOCK.FIXTURE_NOW_MS - 120_000,
}, {
  id: 'conformance-task-complete',
  machine_id: 'studio',
  project: 'team-machine',
  title: 'Seed deterministic fixture rows',
  status: 'done',
  body: 'Complete row used by the production task filter.',
  active_form: null,
  assignees: [],
  labels: ['fixture'],
  priority: 1,
  parent_id: null,
  blocked_by: [],
  placement: null,
  backend: 'file',
  claimed_by: null,
  claimed_at: null,
  sessions: [],
  commits: [],
  recovery_ref: null,
  evidence: {},
  links: [],
  extra: {},
  created_at: FIXTURE_MOCK.FIXTURE_NOW_MS - 7_200_000,
  updated_at: FIXTURE_MOCK.FIXTURE_NOW_MS - 3_600_000,
}]

const FIXTURE_INBOX_ITEMS: readonly InboxItemRow[] = [{
  item_id: 'conformance-inbox-question',
  kind: 'question',
  thread_key: 'conformance-thread',
  thread_title: 'App conformance',
  session_id: 's-codex',
  machine_id: 'studio',
  project_id: 'team-machine',
  title: 'Approve the capture sequence',
  body: 'The deterministic fixture is ready for native and rnx traversal.',
  severity: 'normal',
  payload: { options: [{ label: 'Approve' }, { label: 'Hold' }], awaiting_answer: true },
  created_at_ms: FIXTURE_MOCK.FIXTURE_NOW_MS - 120_000,
  read_at_ms: null,
  answered_at_ms: null,
  answer: null,
  answer_data: null,
  muted: false,
  repeat_count: 1,
  last_repeat_ms: FIXTURE_MOCK.FIXTURE_NOW_MS - 120_000,
}]

const FIXTURE_SHARE_ITEMS: readonly ShareItemRow[] = [
  {
    share_id: 'conformance-share-folder',
    machine_id: 'studio',
    kind: 'folder',
    title: 'gui',
    subtitle: 'Shared workspace folder',
    path: 'gui',
    url: null,
    mime_type: null,
    image_dimensions: null,
    project_id: 'team-machine',
    session_id: 's-codex',
    auto_open: false,
    created_at_ms: FIXTURE_MOCK.FIXTURE_NOW_MS - 180_000,
  },
  {
    share_id: 'conformance-share-file',
    machine_id: 'studio',
    kind: 'file',
    title: 'README.md',
    subtitle: 'Markdown fixture',
    path: 'README.md',
    url: null,
    mime_type: 'text/markdown',
    image_dimensions: null,
    project_id: 'team-machine',
    session_id: 's-codex',
    auto_open: false,
    created_at_ms: FIXTURE_MOCK.FIXTURE_NOW_MS - 240_000,
  },
  {
    share_id: 'conformance-share-url',
    machine_id: 'studio',
    kind: 'url',
    title: 'Team Machine preview',
    subtitle: 'https://example.com',
    path: null,
    url: 'https://example.com',
    mime_type: 'text/html',
    image_dimensions: null,
    project_id: 'team-machine',
    session_id: 's-codex',
    auto_open: true,
    created_at_ms: FIXTURE_MOCK.FIXTURE_NOW_MS - 300_000,
  },
]

const FIXTURE_SITES: readonly SiteRow[] = [{
  site_id: 'conformance-site',
  session_id: 's-codex',
  machine_id: 'studio',
  name: 'Team Machine preview',
  url: 'https://example.com',
  origin: 'https://example.com',
  status: 'live',
  created_at_ms: FIXTURE_MOCK.FIXTURE_NOW_MS - 300_000,
}]

const FIXTURE_LOCAL_SERVERS: readonly LocalServerRow[] = [{
  server_id: 'conformance-server',
  machine_id: 'studio',
  project_id: 'team-machine',
  pid: 4242,
  cwd: '/fixtures/team-machine',
  scheme: 'https',
  host: 'example.com',
  port: 443,
  framework: 'vite',
  name: 'Team Machine preview',
  url: 'https://example.com',
  bundle_url: null,
  hmr_url: null,
  last_seen_ms: FIXTURE_MOCK.FIXTURE_NOW_MS,
}]

type ConformanceScenarioCatalog = {
  readonly core: ConformanceScenario
  readonly loading: ConformanceScenario
  readonly empty: ConformanceScenario
  readonly populated: ConformanceScenario
  readonly error: ConformanceScenario
}

let cachedCatalog: ConformanceScenarioCatalog | undefined

function scenario(
  id: ConformanceScenarioId,
  core: ConformanceCoreFixture,
  scripts: ConformanceScenarioScripts = EMPTY_SCRIPTS,
  drive?: ConformanceDriveState,
): ConformanceScenario {
  let effectiveScripts = scripts
  if (drive && scripts === EMPTY_SCRIPTS) {
    const response = Object.freeze({
      status: 'success' as const,
      payload: Object.freeze({
        catalogId: drive.catalogId,
        checkpointId: drive.checkpointId,
        scenarioState: drive.scenarioState,
        semanticAssertions: drive.semanticAssertions,
      }),
    })
    const responses = Object.freeze({ [drive.checkpointId]: response })
    effectiveScripts = Object.freeze({
      ...EMPTY_SCRIPTS,
      ...(drive.catalogId.startsWith('T') ? { tasks: responses } : {}),
      ...(drive.catalogId.startsWith('I') ? { inbox: responses } : {}),
      ...(drive.catalogId.startsWith('H') || drive.catalogId.startsWith('S')
        ? { share: responses }
        : {}),
      ...(drive.catalogId.startsWith('R') || drive.catalogId.startsWith('X')
        ? { terminal: responses }
        : {}),
      ...(drive.catalogId.startsWith('E') || drive.catalogId.startsWith('B')
        ? { settings: responses }
        : {}),
    })
  }
  return Object.freeze({
    id,
    nowMs: FIXTURE_MOCK.FIXTURE_NOW_MS,
    core,
    scripts: effectiveScripts,
    drive,
  })
}

function populatedConformanceRows(drive?: ConformanceDriveState): FixtureRows {
  const rows: FixtureRows = {
    ...buildFixtureRows(FIXTURE_MOCK),
    tasks: [...FIXTURE_TASKS],
    inboxItems: [...FIXTURE_INBOX_ITEMS],
    shareItems: [...FIXTURE_SHARE_ITEMS],
    sites: [...FIXTURE_SITES],
    localServers: [...FIXTURE_LOCAL_SERVERS],
  }
  if (!drive) return rows

  const title = drive.checkpointLabel
  if (
    drive.catalogId.startsWith('B')
    || drive.catalogId.startsWith('O')
    || drive.catalogId.startsWith('U')
    || drive.catalogId.startsWith('Z')
    || drive.catalogId.startsWith('C')
    || drive.catalogId.startsWith('R')
  ) {
    rows.sessions = rows.sessions.map((session, index) => index === 0
      ? { ...session, title, last_action: drive.stateId }
      : session)
  }
  if (drive.catalogId.startsWith('P')) {
    rows.projects = rows.projects.map((project, index) => index === 0
      ? { ...project, name: title }
      : project)
    rows.worktrees = rows.worktrees.map((worktree, index) => index === 0
      ? { ...worktree, branch: title }
      : worktree)
  }
  if (drive.catalogId.startsWith('T')) {
    rows.tasks = rows.tasks.map((task, index) => index === 0
      ? { ...task, title, active_form: drive.stateId }
      : task)
  }
  if (drive.catalogId.startsWith('I')) {
    rows.inboxItems = rows.inboxItems.map((item, index) => index === 0
      ? { ...item, title, body: drive.semanticAssertions.join(' ') }
      : item)
  }
  if (drive.catalogId.startsWith('H')) {
    rows.shareItems = rows.shareItems.map((item, index) => index === 0
      ? { ...item, title, subtitle: drive.stateId }
      : item)
  }
  if (drive.catalogId.startsWith('S')) {
    rows.sites = rows.sites.map((site, index) => index === 0
      ? { ...site, name: title }
      : site)
    rows.localServers = rows.localServers.map((server, index) => index === 0
      ? { ...server, name: title }
      : server)
  }
  return rows
}

function catalogScenario(id: string): ConformanceScenario | undefined {
  for (const entry of manifest.entries) {
    for (const state of entry.states) {
      const checkpoint = state.checkpoints.find((candidate) => candidate.scenarioId === id)
      if (!checkpoint) continue
      if (
        checkpoint.recipe.kind !== 'automated' ||
        !('state' in checkpoint.recipe) ||
        typeof checkpoint.recipe.state !== 'string' ||
        !('endpoints' in checkpoint.recipe) ||
        !checkpoint.recipe.endpoints
      ) return undefined
      const recipe = checkpoint.recipe
      const drive: ConformanceDriveState = Object.freeze({
        catalogId: entry.id,
        stateId: state.id,
        checkpointId: checkpoint.id,
        checkpointLabel: checkpoint.label,
        scenarioState: recipe.state,
        route: 'route' in recipe && typeof recipe.route === 'string' ? recipe.route : entry.route,
        surfaceSelector: entry.surfaceSelector,
        semanticAssertions: state.semanticAssertions,
        endpointIds: recipe.endpoints.flatMap((endpoint) => 'id' in endpoint ? [endpoint.id] : []),
      })
      const rows = populatedConformanceRows(drive)
      switch (recipe.state) {
        case 'overview-loading':
          return scenario(
            id,
            { status: 'loading', sessionsRead: 'loading', rows: { ...rows, sessions: [] }, model: 'empty' },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'overview-stalled':
          return scenario(
            id,
            {
              status: 'error',
              sessionsRead: 'stalled',
              rows: { ...rows, sessions: [] },
              model: 'empty',
              error: 'Conformance core rows stalled',
            },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'overview-empty':
          return scenario(
            id,
            { status: 'empty', sessionsRead: 'ready', rows: { ...rows, sessions: [] }, model: 'empty' },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'overview-o02-workspace-empty':
          return scenario(
            id,
            { status: 'populated', sessionsRead: 'ready', rows, model: 'fixture' },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'overview-o02-idle-filtered-empty':
          return scenario(
            id,
            {
              status: 'populated',
              sessionsRead: 'ready',
              rows: {
                ...rows,
                sessions: rows.sessions.map((session) => ({
                  ...session,
                  state: 'idle',
                  awaiting_answer: false,
                })),
              },
              model: 'fixture',
            },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'projects-p01-initial-empty-equivalent':
        case 'projects-empty':
          return scenario(
            id,
            {
              status: 'empty',
              sessionsRead: 'ready',
              rows: { ...rows, projects: [], worktrees: [], sessions: [] },
              model: 'empty',
            },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'tasks-empty':
          return scenario(
            id,
            { status: 'populated', sessionsRead: 'ready', rows: { ...rows, tasks: [] }, model: 'fixture' },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'tasks-active-empty':
          return scenario(
            id,
            {
              status: 'populated',
              sessionsRead: 'ready',
              rows: {
                ...rows,
                tasks: rows.tasks.map((task) => ({ ...task, status: 'done' })),
              },
              model: 'fixture',
            },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'inbox-i01-initial-empty-equivalent':
        case 'inbox-i01-filtered-empty':
        case 'inbox-empty':
          return scenario(
            id,
            { status: 'populated', sessionsRead: 'ready', rows: { ...rows, inboxItems: [] }, model: 'fixture' },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'inbox-populated':
        case 'share-populated':
        case 'sites-populated':
        case 'render-failure':
        case 'core-populated':
          return scenario(
            id,
            { status: 'populated', sessionsRead: 'ready', rows, model: 'fixture' },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'inbox-read':
          return scenario(
            id,
            {
              status: 'populated',
              sessionsRead: 'ready',
              rows: {
                ...rows,
                inboxItems: rows.inboxItems.map((item) => ({
                  ...item,
                  read_at_ms: FIXTURE_MOCK.FIXTURE_NOW_MS,
                })),
              },
              model: 'fixture',
            },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'share-h01-initial-empty-equivalent':
        case 'share-empty':
          return scenario(
            id,
            { status: 'populated', sessionsRead: 'ready', rows: { ...rows, shareItems: [] }, model: 'fixture' },
            EMPTY_SCRIPTS,
            drive,
          )
        case 'sites-s01-initial-empty-equivalent':
        case 'sites-empty':
          return scenario(
            id,
            {
              status: 'populated',
              sessionsRead: 'ready',
              rows: { ...rows, sites: [], localServers: [] },
              model: 'fixture',
            },
            EMPTY_SCRIPTS,
            drive,
          )
        default:
          return scenario(
            id,
            { status: 'populated', sessionsRead: 'ready', rows, model: 'fixture' },
            EMPTY_SCRIPTS,
            drive,
          )
      }
    }
  }
  return undefined
}

function scenarioCatalog(): ConformanceScenarioCatalog {
  if (cachedCatalog) return cachedCatalog

  const fixtureRows = buildFixtureRows(FIXTURE_MOCK, fixtureSessionScale())
  const emptySessionRows: FixtureRows = {
    ...fixtureRows,
    sessions: [],
  }
  cachedCatalog = Object.freeze({
    core: scenario('core', {
      status: 'populated',
      sessionsRead: 'ready',
      rows: fixtureRows,
      model: 'fixture',
    }),
    loading: scenario('core-loading', {
      status: 'loading',
      sessionsRead: 'loading',
      rows: emptySessionRows,
      model: 'empty',
    }),
    empty: scenario('core-empty', {
      status: 'empty',
      sessionsRead: 'ready',
      rows: emptySessionRows,
      model: 'empty',
    }),
    populated: scenario('core-populated', {
      status: 'populated',
      sessionsRead: 'ready',
      rows: fixtureRows,
      model: 'fixture',
    }),
    error: scenario('core-error', {
      status: 'error',
      sessionsRead: 'stalled',
      rows: emptySessionRows,
      model: 'empty',
      error: 'Conformance core rows failed to load',
    }),
  })
  return cachedCatalog
}

export function conformanceScenarioForId(id: string): ConformanceScenario | undefined {
  const catalog = scenarioCatalog()
  switch (id) {
    case 'core':
      return catalog.core
    case 'core-loading':
      return catalog.loading
    case 'core-empty':
      return catalog.empty
    case 'core-populated':
      return catalog.populated
    case 'core-error':
      return catalog.error
    default:
      return catalogScenario(id)
  }
}

export function createConformanceScenarioController(
  initialId?: string,
): ConformanceScenarioController {
  let current: ConformanceScenario | null = null
  const listeners = new Set<() => void>()

  if (initialId) {
    const initial = conformanceScenarioForId(initialId)
    if (!initial) throw new Error(`unknown Team Machine conformance scenario: ${initialId}`)
    current = initial
  }

  return {
    getScenario: () => current,
    setScenario(id) {
      const next = conformanceScenarioForId(id)
      if (!next) throw new Error(`unknown Team Machine conformance scenario: ${id}`)
      if (next === current) return
      consumedRenderFailureScenarioId = undefined
      current = next
      listeners.forEach((listener) => listener())
    },
    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
  }
}

const configuredConformanceBuild =
  envValue('VITE_TM_CONFORMANCE_BUILD') || envValue('TM_CONFORMANCE_BUILD')
const configuredInitialScenario =
  envValue('VITE_TM_CONFORMANCE_SCENARIO') || envValue('TM_CONFORMANCE_SCENARIO')

export function conformanceControllerEnabled(
  build: string | undefined,
  initialScenario: string | undefined,
): boolean {
  return !!build?.trim() && !!initialScenario?.trim()
}

const initialScenarioId = conformanceControllerEnabled(
  configuredConformanceBuild,
  configuredInitialScenario,
)
  ? configuredInitialScenario
  : undefined
const controller = createConformanceScenarioController(initialScenarioId)

export function getConformanceScenario(): ConformanceScenario | null {
  return controller.getScenario()
}

export function subscribeConformanceScenario(listener: () => void): () => void {
  return controller.subscribe(listener)
}

export function setScenario(id: string): void {
  if (!configuredConformanceBuild?.trim()) {
    throw new Error('TM_CONFORMANCE_BUILD must be embedded to enable Team Machine conformance')
  }
  if (!controller.getScenario()) {
    throw new Error('TM_CONFORMANCE_SCENARIO must select the initial scenario before app startup')
  }
  controller.setScenario(id)
}

export function buildConformanceBuildMarker(commit: string | undefined): string | undefined {
  const value = commit?.trim()
  return value ? `conformance-build-${value}` : undefined
}

export function conformanceScenarioMarkerId(id: string): string {
  return `conformance-scenario-${id.replaceAll('/', '--')}`
}

export function conformanceBuildMarker(): string | undefined {
  return buildConformanceBuildMarker(configuredConformanceBuild)
}

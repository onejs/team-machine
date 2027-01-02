import { fakeMachine, fakeProject, fakeSession, fakeWorktree } from '~/features/tm/testRows'
import { buildOverview, overviewMachines } from '~/interface/tm/overviewModel'
import { autoLaunchMachineId, defaultLaunchMachineId, dedupeProjectsAcrossMachines, machineLaunchNotice, machinePickerOptions, orderMachineCards } from './machinePicker'

// three machines share the "team-machine" repo (same root_commit) with their own project
// rows + primary trees; "air" is online but has no checkout; "old-laptop" is offline.
const projects = [
  fakeProject('proj-personal', { name: 'team-machine', machine_id: 'personal', root_commit: 'abc', branch: 'main' }),
  fakeProject('proj-porter64', { name: 'team-machine', machine_id: 'porter64', root_commit: 'abc', branch: 'main' }),
  fakeProject('proj-mini', { name: 'team-machine', machine_id: 'mini', root_commit: 'abc', branch: 'main' }),
]
const worktrees = [
  fakeWorktree('tree-personal', { project_id: 'proj-personal', machine_id: 'personal', kind: 'primary', branch: 'main' }),
  fakeWorktree('tree-porter64', { project_id: 'proj-porter64', machine_id: 'porter64', kind: 'primary', branch: 'main' }),
  fakeWorktree('tree-mini', { project_id: 'proj-mini', machine_id: 'mini', kind: 'primary', branch: 'trunk' }),
]
const machines = [
  fakeMachine('porter64', { label: 'pro 64', role: 'peer', online: true }),
  fakeMachine('personal', {
    label: 'personal',
    role: 'self',
    online: true,
    cpu_idle_percent: 35,
    battery_percent: 73,
    memory_available_bytes: 16_000_000_000,
    disk_free_bytes: 80 * 1024 ** 3,
    home_disk_free_bytes: null,
  }),
  fakeMachine('mini', { label: 'mini', role: 'peer', online: true }),
  fakeMachine('air', { label: 'air', role: 'peer', online: true }),
  fakeMachine('old-laptop', { label: 'old laptop', role: 'peer', online: false }),
]

const sessions = [
  fakeSession('s-personal', { machine_id: 'personal' }),
  fakeSession('s-porter64-1', { machine_id: 'porter64' }),
  fakeSession('s-porter64-2', { machine_id: 'porter64' }),
  fakeSession('s-hidden', { machine_id: 'personal', roster_hidden: true }),
  fakeSession('s-exited', { machine_id: 'mini', state: 'exited' }),
]
const options = machinePickerOptions('proj-personal', projects, worktrees, machines, sessions)

// offline machine dropped; the other four survive.
if (options.length !== 4) {
  throw new Error(`expected 4 online machines, got ${options.length}: ${options.map((o) => o.id).join(',')}`)
}

// self first, then peers alphabetically by label (air, mini, pro 64), never by last_seen.
const order = options.map((o) => o.id)
if (order.join(',') !== 'personal,air,mini,porter64') {
  throw new Error(`expected self-first + peers-by-label, got ${order.join(',')}`)
}

const personal = options[0]!
if (
  !personal.isSelf ||
  personal.disabled ||
  personal.treeId !== 'tree-personal' ||
  personal.detail !== '1 agent' ||
  personal.cpuIdlePercent !== 35 ||
  personal.batteryPercent !== 73 ||
  personal.memoryAvailableBytes !== 16_000_000_000 ||
  personal.diskFreeBytes !== 80 * 1024 ** 3
) {
  throw new Error(`self card wrong: ${JSON.stringify(personal)}`)
}

// porter64 remapped via root_commit to its own project + tree.
const porter64 = options.find((o) => o.id === 'porter64')!
if (porter64.isSelf || porter64.disabled || porter64.projectId !== 'proj-porter64' || porter64.treeId !== 'tree-porter64' || porter64.detail !== '2 agents') {
  throw new Error(`porter64 remap wrong: ${JSON.stringify(porter64)}`)
}

const mini = options.find((o) => o.id === 'mini')!
if (mini.detail !== '0 agents') {
  throw new Error(`expected mini detail '0 agents', got '${mini.detail}'`)
}

// air is online but has no checkout → disabled "no checkout".
const air = options.find((o) => o.id === 'air')!
if (!air.disabled || air.detail !== 'no checkout' || air.treeId) {
  throw new Error(`air should be a disabled no-checkout card: ${JSON.stringify(air)}`)
}

// unknown base project → empty (nothing to pick).
if (machinePickerOptions('missing', projects, worktrees, machines).length !== 0) {
  throw new Error('expected empty options for unknown base project')
}

{
  const warn = 'free disk 21 GiB is under the 25 GiB floor'
  const deny = 'free disk 1 GiB is under the 2 GiB floor'
  const rows = [
    fakeMachine('personal', { role: 'self', launch_admission: { status: 'deny', reason: deny } }),
    fakeMachine('porter64', { launch_admission: { status: 'warn', reason: warn } }),
    fakeMachine('mini', { online: false }),
  ]
  const cards = machinePickerOptions('proj-personal', projects, worktrees, rows)
  const selected = defaultLaunchMachineId(cards, 'personal')
  const warning = cards.find((card) => card.id === selected)
  const blocked = cards.find((card) => card.id === 'personal')
  if (selected !== 'porter64' || warning?.treeId !== 'tree-porter64' || machineLaunchNotice(warning)?.reason !== warn) {
    throw new Error('the warned peer should be launchable in its own checkout when the preferred machine is blocked')
  }
  if (!blocked?.disabled || machineLaunchNotice(blocked)?.reason !== deny ||
    defaultLaunchMachineId(cards.filter((card) => card.id !== 'porter64'), 'personal') !== undefined ||
    cards.find((card) => card.id === 'mini')?.detail !== 'offline') {
    throw new Error('blocked machines should show their reason and stay out of the default selection')
  }
}

// auto starts on the freest machine that takes automatic work, not the project's own one.
{
  const row = (id: string, idle: number, cores: number, placement: 'pool' | 'last_resort' | 'explicit') =>
    fakeMachine(id, { role: id === 'personal' ? 'self' : 'peer', online: true, cpu_idle_percent: idle, cores, launch_admission: { status: 'allow', placement } })
  const pick = (rows: ReturnType<typeof row>[], current?: string) =>
    autoLaunchMachineId(machinePickerOptions('proj-personal', projects, worktrees, rows), 'personal', current)
  const busy = [row('personal', 90, 16, 'last_resort'), row('porter64', 60, 18, 'pool'), row('mini', 95, 10, 'explicit')]
  const picks = [
    pick(busy),
    pick([row('personal', 20, 16, 'last_resort'), row('porter64', 60, 18, 'explicit')]),
    pick([row('personal', 50, 16, 'pool'), row('porter64', 60, 16, 'pool')], 'personal'),
    pick([row('personal', 10, 16, 'pool'), row('porter64', 60, 16, 'pool')], 'personal'),
    pick([fakeMachine('personal', { role: 'self', online: true })]),
  ]
  if (picks.join(',') !== 'porter64,personal,personal,porter64,personal') throw new Error(`auto machine wrong: ${picks.join(',')}`)
}

// menu dedupe: the same repo on three machines collapses to ONE row, preferring the
// self machine's project; a peer-only project survives as its peer row.
const dedupeProjects = [
  fakeProject('proj-porter64', { name: 'team-machine', machine_id: 'porter64', root_commit: 'abc' }),
  fakeProject('proj-personal', { name: 'team-machine', machine_id: 'personal', root_commit: 'abc' }),
  fakeProject('proj-mini', { name: 'team-machine', machine_id: 'mini', root_commit: 'abc' }),
  fakeProject('proj-air-only', { name: 'airthing', machine_id: 'air', root_commit: 'zzz' }),
  fakeProject('proj-tmp-mini', { name: 'tmp', machine_id: 'mini' }),
  fakeProject('proj-tmp-porter64', { name: 'tmp', machine_id: 'porter64' }),
]
const deduped = dedupeProjectsAcrossMachines(dedupeProjects, machines)
const dedupedIds = deduped.map((p) => p.project_id)
if (dedupedIds.join(',') !== 'proj-personal,proj-air-only,proj-tmp-mini') {
  throw new Error(`dedupe wrong: ${dedupedIds.join(',')}`)
}

const preferred = orderMachineCards(options)
const preferredOrder = preferred.map((o) => o.id)
if (preferredOrder.join(',') !== 'porter64,mini,personal,air') {
  throw new Error(`expected pro first and no-checkout last, got ${preferredOrder.join(',')}`)
}

const recent = orderMachineCards(options, ['mini', 'porter64'])
const recentOrder = recent.map((o) => o.id)
if (recentOrder.join(',') !== 'mini,porter64,personal,air') {
  throw new Error(`expected recents first then remaining, got ${recentOrder.join(',')}`)
}

// regression (stowe-64 missing from the + sheet): an offline machine that still
// hosts live sessions (federation flap past PEER_OFFLINE_MS, so its Zero row
// reads online:false) must stay in the picker as a disabled "offline" card —
// the overview list never dropped it, so the picker must not either. a live
// session whose machine row has not replicated gets the same card (same label
// the list's presence-gap chip uses). an offline machine with no live sessions
// stays hidden in both views.
{
  const flapMachines = [
    fakeMachine('self', { label: 'self', role: 'self', online: true }),
    fakeMachine('canvas64', { label: 'stowe-64', role: 'peer', online: false }),
    fakeMachine('dead', { label: 'dead', role: 'peer', online: false }),
  ]
  const flapProjects = [
    fakeProject('p-self', { name: 'team-machine', machine_id: 'self', root_commit: 'abc', branch: 'main' }),
    fakeProject('p-studio', { name: 'team-machine', machine_id: 'canvas64', root_commit: 'abc', branch: 'main' }),
  ]
  const flapTrees = [
    fakeWorktree('t-self', { project_id: 'p-self', machine_id: 'self', kind: 'primary', branch: 'main' }),
    fakeWorktree('t-studio', { project_id: 'p-studio', machine_id: 'canvas64', kind: 'primary', branch: 'main' }),
  ]
  const flapSessions = [
    fakeSession('s-studio', { project_id: 'p-studio', machine_id: 'canvas64', state: 'running', started_at_ms: 1 }),
    fakeSession('s-ghost', { project_id: 'p-self', machine_id: 'ghost-1', state: 'running', started_at_ms: 2 }),
  ]
  const flapCards = buildOverview(flapSessions, flapProjects, flapTrees, flapMachines)
  const listIds = overviewMachines(flapCards, flapMachines).map((m) => m.machineId)
  const flapOptions = machinePickerOptions('p-self', flapProjects, flapTrees, flapMachines, flapSessions)
  const pickerIds = flapOptions.map((o) => o.id)
  if ([...listIds].sort().join(',') !== [...pickerIds].sort().join(',')) {
    throw new Error(`picker/list disagree: list=[${listIds.join(',')}] picker=[${pickerIds.join(',')}]`)
  }
  const studio = flapOptions.find((o) => o.id === 'canvas64')!
  if (!studio || !studio.disabled || studio.detail !== 'offline') {
    throw new Error(`flapped stowe-64 must be a disabled offline card: ${JSON.stringify(studio)}`)
  }
  const ghost = flapOptions.find((o) => o.id === 'ghost-1')!
  if (!ghost || !ghost.disabled || ghost.detail !== 'offline' || ghost.label !== 'ghost-1') {
    throw new Error(`row-less live machine must be a disabled offline card: ${JSON.stringify(ghost)}`)
  }
  if (ghost.memoryAvailableBytes !== null || ghost.diskFreeBytes !== null) {
    throw new Error(`row-less card must not invent memory/disk: ${JSON.stringify(ghost)}`)
  }
  if (flapOptions.some((o) => o.id === 'dead')) {
    throw new Error('offline machine with no live sessions must stay hidden')
  }
  const self = flapOptions.find((o) => o.id === 'self')!
  if (!self || self.disabled) {
    throw new Error(`online self with checkout must stay enabled: ${JSON.stringify(self)}`)
  }
}

console.log('machinePicker.test passed')

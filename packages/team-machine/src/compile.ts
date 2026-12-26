// compile a Team Machine tree into the one JSON document the engine reads.
// usage: bun compile.ts --machine <id> --label <label> <root>...
// roots layer in order (shipped defaults, then the user's tree, then a
// project's .team-machine); a later file at the same path replaces an earlier
// one, and fleet.ts files merge key by key.
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs'
import { pluginDefinition, type PluginSpec } from './plugins.js'
import { basename, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { KIND, type AgentSpec, type ScriptSpec, type FleetSpec, type MachineSpec, type ModelSpec, type ProviderSpec, type RuleSpec, type ScheduleSpec, type EventSpec, type ChannelSpec } from './index.js'

type Json = null | boolean | number | string | Json[] | { [key: string]: Json }
type Obj = { [key: string]: any }

const FOLDERS = { models: 'model', schedules: 'schedule', events: 'event', rules: 'rule', scripts: 'script', channels: 'channel' } as const

// a rule named for a gate becomes that synchronous event's hook
const GATES: Record<string, string> = {
  'tool-call': 'tool.before',
  'task-create': 'task.create.before',
  'task-update': 'task.update.before',
  'task-slots': 'task.slots.before',
  'session-resume': 'session.resume.before',
}
const EVENT_NAMES = new Set([
  'tool.before', 'tool.after', 'prompt.submit', 'turn.stop', 'session.start', 'session.end', 'notification',
  'session.started', 'session.ended', 'session.state', 'session.finished', 'turn.started', 'turn.ended',
  'question.asked', 'message.sent', 'session.action', 'share.created', 'inbox.answered', 'task.updated',
  'account.limited', 'machine.pressure', 'process.sampled',
])
const ID = /^[a-z0-9][a-z0-9._-]*$/

class TreeError extends Error {}
const fail = (file: string, message: string): never => {
  throw new TreeError(`${file}: ${message}`)
}

function parseArgs(argv: string[]) {
  const roots: string[] = []
  let machine = ''
  let label = ''
  let project = false
  let models = ''
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!
    if (arg === '--machine') machine = argv[++i] ?? ''
    else if (arg === '--label') label = argv[++i] ?? ''
    else if (arg === '--project') project = true
    else if (arg === '--models') models = argv[++i] ?? ''
    else roots.push(arg)
  }
  return { roots, machine, label, project, models }
}

/** a repository's tree adds agents, scripts, schedules, events and tool-call guards; checked before anything is imported */
export function checkProject(root: string) {
  const refused = ['fleet.ts', 'models', 'channels'].filter((name) => existsSync(join(root, name)))
  refused.push(...tsFiles(join(root, 'rules')).filter((name) => name !== 'tool-call.ts').map((name) => `rules/${name}`))
  if (refused.length) fail(root, `a repository's tree cannot define ${refused.join(', ')}; those belong to the fleet`)
}

const isObject = (value: unknown): value is Obj => typeof value === 'object' && value !== null && !Array.isArray(value)

/** objects merge key by key, null removes a key, anything else (arrays too) replaces.
 * settings keep a null no layer below sets (never ask before a resume). `written` is what
 * tm recorded, where null only ever means removed. */
export function merge(base: unknown, over: unknown, written = false): any {
  if (!isObject(over) || (!isObject(base) && !written)) return over === undefined ? base : over
  const out: Obj = isObject(base) ? { ...base } : {}
  for (const [key, value] of Object.entries(over)) {
    if (value === null) delete out[key]
    else out[key] = merge(out[key], value, written)
  }
  return out
}

const tsFiles = (dir: string) =>
  existsSync(dir)
    ? readdirSync(dir, { withFileTypes: true })
        .filter((entry) => entry.isFile() && entry.name.endsWith('.ts') && !entry.name.endsWith('.test.ts') && !entry.name.startsWith('.'))
        .map((entry) => entry.name)
        .sort()
    : []
const subdirs = (dir: string) =>
  existsSync(dir)
    ? readdirSync(dir, { withFileTypes: true })
        .filter((entry) => entry.isDirectory() && !entry.name.startsWith('.') && entry.name !== 'node_modules')
        .map((entry) => entry.name)
        .sort()
    : []

/** relative id -> absolute file, later roots winning */
function collect(roots: string[]) {
  const files = new Map<string, string>()
  // schedules and models layer: a later file overrides an earlier one, or only flips it on or off
  const schedules = new Map<string, string[]>()
  const modelLayers = new Map<string, string[]>()
  const fleets: string[] = []
  const put = (id: string, file: string) => files.set(id, file)
  for (const [index, root] of roots.entries()) {
    if (!existsSync(root)) continue
    for (const name of ['fleet.ts', ...(index === roots.length - 1 || index > 0 ? ['fleet.local.ts'] : [])]) {
      if (existsSync(join(root, name))) fleets.push(join(root, name))
    }
    if (existsSync(join(root, 'instructions.md'))) put('instructions', join(root, 'instructions.md'))
    for (const folder of Object.keys(FOLDERS)) {
      const dir = join(root, folder)
      for (const filename of tsFiles(dir)) {
        const name = basename(filename, '.ts')
        const file = join(dir, filename)
        if (folder === 'schedules') schedules.set(name, [...(schedules.get(name) ?? []), file])
        else put(`${folder}/${name}`, file)
        if (folder === 'models') modelLayers.set(name, [...(modelLayers.get(name) ?? []), file])
      }
      // events/<event>/<name>.ts: several handlers for one event
      if (folder === 'events') {
        for (const event of subdirs(dir)) {
          for (const name of tsFiles(join(dir, event))) put(`events/${event}/${basename(name, '.ts')}`, join(dir, event, name))
        }
      }
    }
    for (const id of subdirs(join(root, 'plugins'))) {
      const dir = join(root, 'plugins', id)
      const parts = readdirSync(dir).sort()
      if (!parts.length) fail(dir, 'empty plugin folder')
      for (const name of parts) {
        if (name.endsWith('.md') || name === 'preview.json' || name === 'plugin.ts') put(`plugins/${id}/${name}`, join(dir, name))
      }
    }
    const agents = join(root, 'agents')
    for (const name of tsFiles(agents)) put(`agents/${basename(name, '.ts')}`, join(agents, name))
    for (const name of subdirs(agents)) {
      if (existsSync(join(agents, name, 'agent.ts'))) put(`agents/${name}`, join(agents, name, 'agent.ts'))
    }
    for (const name of subdirs(join(root, 'skills'))) {
      if (existsSync(join(root, 'skills', name, 'SKILL.md'))) put(`skills/${name}`, join(root, 'skills', name))
    }
  }
  return { files, fleets, schedules, modelLayers }
}

// `// tm <kind> enabled: false` as a file's last line: what Settings writes to turn one off
function enabledMarker(kind: 'schedule' | 'model', file: string): boolean | undefined {
  const value = new RegExp(`(?:^|\\n)// tm ${kind} enabled: (true|false)$`).exec(readFileSync(file, 'utf8').trimEnd())?.[1]
  return value === undefined ? undefined : value === 'true'
}

function definition<K extends string>(file: string, kind: K, value: any): any {
  if (!isObject(value) && typeof value !== 'function') fail(file, `default export must be define${kind[0]!.toUpperCase()}${kind.slice(1)}(...)`)
  const found = (value as any)[KIND]
  if (found !== kind) fail(file, `exports ${found ? `a ${found}` : 'something that is not a define* call'}, but files in this folder are ${kind}s`)
  return value
}

async function load<K extends string>(file: string, kind: K): Promise<any> {
  return definition(file, kind, (await import(pathToFileURL(file).href)).default)
}

// ---------------------------------------------------------------- translation into engine shapes

function runnerGroups(sizes: FleetSpec['sizes']): Obj {
  const out: Obj = {}
  for (const [size, ladder] of Object.entries(sizes ?? {})) out[size] = ladder
  return out
}

function agentDefinition(name: string, file: string, spec: AgentSpec, models: Record<string, Pick<ModelSpec, 'provider' | 'id'>>): Obj {
  const start = spec.start ?? (spec.standing ? 'always' : 'manual')
  const workspace = spec.workspace ?? 'project'
  const definition: Obj = {
    schema: 1,
    ...(spec.description ? { description: spec.description } : {}),
    permissions: qualify(spec.permissions ?? 'worker'),
    spawn_parenting: spec.children ?? 'owned',
    lifecycle: {
      activation: start,
      placement: spec.scope ?? 'project',
      restart: spec.restart ?? (spec.standing ? 'always' : 'never'),
      ...(spec.idleRestart ? { 'idle-restart': spec.idleRestart } : {}),
      auto_reap: spec.reap ?? false,
      project_activity: spec.projectActivity ?? workspace === 'project',
      start: spec.proactive ? 'proactive' : 'on-demand',
    },
    workspace: typeof workspace === 'string' ? { kind: workspace } : { kind: 'path', path: workspace.path },
    presentation: {
      label: spec.label ?? name,
      create_session: spec.menu ?? true,
      ...(spec.icon ? { icon: spec.icon } : {}),
      ...(spec.pinned !== undefined ? { pinned: spec.pinned } : {}),
      ...(spec.parked ? { parked: true } : {}),
    },
  }
  const options: Obj = { ...(spec.options ?? {}) }
  if (spec.compactAt) options.compact_at = spec.compactAt
  const single = typeof spec.model === 'string' ? spec.model : undefined
  if (single && models[single]) {
    definition.runner = models[single]!.provider
    options.model = models[single]!.id
  } else if (spec.model) {
    const choices = typeof spec.model === 'string' ? [spec.model] : spec.model
    // a list with selectors (group:, profile:, model:) is an ordered fallback chain
    if (choices.some((choice) => choice.includes(':'))) definition.who = choices
    else definition.runners = choices
  }
  if (spec.size) definition.group = spec.size
  if (Object.keys(options).length) definition.options = options
  if (spec.effort) definition.effort_level = spec.effort
  if (spec.account) definition.account = spec.account
  if (spec.accounts?.pool) definition.account_pool = spec.accounts.pool
  if (spec.accounts?.strategy) definition.account_strategy = spec.accounts.strategy.replace(/-/g, '_')
  if (spec.parent) definition.parent = spec.parent
  if (spec.readOnly) definition.isolation = 'read-only'
  if (spec.sidecars !== undefined) definition.sidecars = spec.sidecars
  if (spec.inbox) {
    definition.inbox = {
      ...(spec.inbox.interval ? { interval: spec.inbox.interval } : {}),
      ...(spec.inbox.release ? { release: spec.inbox.release.replace('-', '_') } : {}),
      ...(spec.inbox.task ? { task: spec.inbox.task } : {}),
    }
  }
  return definition
}

const qualify = (id: string) => (id.includes(':') ? id : `global:${id}`)

function hookOptions(spec: Obj) {
  const out: Obj = {}
  if (spec.machines) out.machines = spec.machines
  if (spec.env) out.env = spec.env
  if (spec.cwd) out.cwd = spec.cwd
  if (spec.every) out.every = spec.every
  if (spec.cron) out.cron = spec.cron
  if (spec.timeout) out.timeout = spec.timeout
  if (spec.notify) out.notify = spec.notify
  if (spec.notifySuccess) out.notify_success = true
  if (spec.messenger) out.messenger = spec.messenger
  if (spec.background) out.background = true
  return out
}

function scriptDefinition(name: string, spec: ScriptSpec): Obj {
  return {
    schema: 1,
    title: spec.title ?? name[0]!.toUpperCase() + name.slice(1).replace(/-/g, ' '),
    description: spec.description,
    menu: { surfaces: spec.menu?.surfaces ?? [], order: spec.menu?.order ?? 0 },
    context: {
      session: spec.needs?.session ?? 'none',
      summary: spec.needs?.summary ?? 'none',
      recent_output_lines: spec.needs?.recentOutputLines ?? 0,
      composer_text: spec.needs?.composerText ?? 'none',
    },
    arguments: spec.arguments ?? { type: 'object', additionalProperties: false },
    limits: {
      max_concurrent_agents: spec.limits?.maxConcurrentAgents ?? 1,
      max_total_agents: spec.limits?.maxTotalAgents ?? 1,
      timeout_seconds: seconds(spec.limits?.timeout ?? '10m'),
      ...(spec.limits?.exclusive ? { exclusive: spec.limits.exclusive } : {}),
    },
    allowed_worker_selectors: (spec.workers ?? []).map(({ size, agent, permissions, who }) => ({
      ...(size ? { group: size } : {}),
      ...(agent ? { profile: agent } : {}),
      ...(permissions ? { permissions: qualify(permissions) } : {}),
      ...(who ? { who } : {}),
    })),
    host_calls: spec.hostCalls ?? [],
  }
}

function seconds(duration: string): number {
  const match = /^(\d+)(s|m|h|d)$/.exec(duration)
  if (!match) throw new TreeError(`\`${duration}\` is not a duration like 30s, 10m, 2h or 1d`)
  return Number(match[1]) * { s: 1, m: 60, h: 3600, d: 86400 }[match[2] as 's' | 'm' | 'h' | 'd']
}

// ---------------------------------------------------------------- compile

/** `repository` marks a repository's own tree: its agents name the fleet's enabled models, and its schedules stay out of `hooks` for the engine to add to the fleet's */
export async function compile(roots: string[], machine: { id: string; label: string }, repository?: { models: Record<string, Pick<ModelSpec, 'provider' | 'id'>> }) {
  const { files, fleets, schedules, modelLayers } = collect(roots)
  const sources = new Set<string>()

  const fleetLayers: FleetSpec[] = []
  for (const file of fleets) {
    sources.add(file)
    fleetLayers.push(await load(file, 'fleet'))
  }
  const plainFleet = fleetLayers.reduce<Obj>((fleet, layer) => merge(fleet, layer), {})

  const byFolder = (folder: string) => [...files].filter(([id]) => id.startsWith(`${folder}/`)).map(([id, file]) => ({ id, name: id.slice(folder.length + 1), file }))

  const registries: Obj[] = []
  let preferences: Obj = {}
  for (const root of roots) {
    const path = join(root, 'fleet.json')
    if (!existsSync(path)) continue
    sources.add(path)
    const { access, model_settings, ...registry } = JSON.parse(readFileSync(path, 'utf8')) ?? {}
    if (model_settings) preferences = merge(preferences, model_settings, true)
    registries.push(registry)
  }

  // every model, and the enabled ones everything else is built from
  type Listing = ModelSpec & {
    enabled: boolean
    efforts: { id: string; label: string; offered: boolean }[]
    starts_at?: string
    new_chat?: boolean
  }
  const listed: Record<string, Listing> = {}
  for (const [name, layers] of modelLayers) {
    let spec: ModelSpec | undefined
    let enabled = true
    for (const file of layers) {
      if (!ID.test(name)) fail(file, 'model names are lowercase letters, digits, dots and dashes')
      sources.add(file)
      const value = (await import(pathToFileURL(file).href)).default
      const override = enabledMarker('model', file)
      if (value !== undefined) {
        spec = definition(file, 'model', value)
        enabled = true
      } else if (!spec || override === undefined) {
        fail(file, 'a model override needs an earlier definition and an enabled marker')
      }
      if (override !== undefined) enabled = override
    }
    const model = spec!
    const settings = preferences.models?.[name]
    const provider = plainFleet.providers?.[model.provider]
    const choices = (provider?.options?.effort?.values ?? []) as Obj[]
    const levels = model.compatibleWith?.effort ?? choices.map(choice => choice.value)
    const efforts = levels.map(id => ({
      id, label: choices.find(choice => choice.value === id)?.label ?? id,
      offered: !settings?.hidden?.includes(id),
    }))
    const available = efforts.filter(item => item.offered)
    if (efforts.length && !available.length) fail(layers.at(-1)!, 'a model needs at least one effort')
    const starts_at = [settings?.starts_at, model.effort?.standard, provider?.defaults?.effort]
      .find(value => available.some(item => item.id === value)) ?? available[0]?.id
    listed[name] = {
      ...model, enabled: settings?.enabled ?? enabled, efforts, starts_at,
      ...(efforts.length ? { compatibleWith: { ...model.compatibleWith, effort: available.map(item => item.id) } } : {}),
    }
  }
  if (listed[preferences.start_model]?.enabled) listed[preferences.start_model]!.new_chat = true
  const models: Record<string, Listing> = Object.fromEntries(Object.entries(listed).filter(([, model]) => model.enabled))
  // a size ladder drops members naming a disabled model (opus, claude-opus, claude-opus-high)
  const disabled = Object.entries(listed).filter(([, model]) => !model.enabled)
  const namesDisabled = (member: string) => disabled.some(([name, model]) => {
    const rest = member.startsWith(`${model.provider}-`) ? member.slice(model.provider.length + 1) : member
    return rest === name || (rest.startsWith(`${name}-`) && !rest.slice(name.length + 1).includes('-'))
  })
  if (disabled.length && plainFleet.sizes) {
    const keep = (members: string[]) => members.filter((member) => !namesDisabled(member))
    const sizes: Obj = {}
    for (const [size, members] of Object.entries(plainFleet.sizes as Record<string, string[]>)) {
      if (keep(members).length) sizes[size] = keep(members)
    }
    plainFleet.sizes = sizes
  }

  const machineKey = Object.entries(plainFleet.machines ?? {}).find(([label, spec]) => (spec as MachineSpec).id === machine.id || label === machine.label)?.[0]
  const machinePolicies: Obj = {}
  for (const [label, spec] of Object.entries(plainFleet.machines ?? {})) {
    const { id: _id, settings: _settings, ...policy } = spec as MachineSpec
    if (Object.keys(policy).length) machinePolicies[label] = policy
  }
  const effortLevels: Obj = {}
  const modelSizes: Obj = {}
  const prices: Obj[] = []
  for (const [name, model] of Object.entries(models)) {
    if (model.effort) effortLevels[name] = model.effort
    if (model.size) modelSizes[model.id] = model.size
    if (model.price) {
      prices.push({ model: model.id, input_per_million: model.price.input, output_per_million: model.price.output, ...(model.price.cacheRead === undefined ? {} : { cache_read_per_million: model.price.cacheRead }) })
    }
  }
  // what the tree derives sits under explicit settings, then this machine's overlay
  let engine: Obj = {
    schema: 1,
    ...(Object.keys(machinePolicies).length ? { machines: machinePolicies } : {}),
    ...(plainFleet.accounts ? { accounts: { providers: plainFleet.accounts } } : {}),
    ...(plainFleet.sizes ? { runner_groups: runnerGroups(plainFleet.sizes) } : {}),
    ...(Object.keys(effortLevels).length ? { effort_levels: effortLevels } : {}),
    ...(Object.keys(modelSizes).length ? { model_permission_groups: modelSizes } : {}),
  }
  // settings lists layer documents in order, even when an earlier fleet used one object.
  const applySettings = (select: (layer: FleetSpec) => FleetSpec['settings']) => {
    for (const part of fleetLayers.flatMap(layer => select(layer) ?? [])) {
      if (part) engine = merge(engine, part)
    }
  }
  applySettings(layer => layer.settings)
  // what tm commands write fleet-wide (accounts, the cloud writer default), over fleet.ts
  for (const recorded of registries) {
    engine = merge(engine, recorded, true)
    for (const [provider, settings] of Object.entries((recorded.accounts?.providers ?? {}) as Record<string, Obj>)) {
      const current = engine.accounts?.providers?.[provider]
      if (current && settings?.default_account) delete current.active_account_file
      if (current && settings?.accounts?.[current.default_account] === null) delete current.default_account
    }
  }
  if (machineKey) applySettings(layer => layer.machines?.[machineKey]?.settings)

  // providers become runners, each listing its models
  const runners: Obj = {}
  for (const [name, provider] of Object.entries((plainFleet.providers ?? {}) as Record<string, ProviderSpec>)) {
    const own = Object.entries(models).filter(([, model]) => model.provider === name)
    const { adapter, command, environment, options, defaults, ...rest } = provider
    const runner: Obj = { schema: 1, adapter, ...rest }
    if (command) runner.command = command
    if (environment) runner.environment = environment
    runner.options = { ...(options ?? {}) }
    const definesModels = Object.values(listed).some(model => model.provider === name)
    if (definesModels && !own.length) continue
    if (own.length) {
      const effort = runner.options.effort
      if (effort?.type === 'enum') {
        const values = new Map(effort.values.map((item: Obj) => [item.value, item]))
        for (const [, model] of own) {
          for (const { id, label } of model.efforts) {
            if (!values.has(id)) values.set(id, { value: id, label })
          }
        }
        runner.options.effort = { ...effort, values: [...values.values()] }
      }
      runner.options.model = {
        type: 'enum',
        label: 'Model',
        values: own.map(([short, model]) => ({
          value: model.id,
          label: model.label ?? short,
          name: short,
          starts_at: model.starts_at,
          new_chat: model.new_chat,
          ...(model.compactAt ? { compact_at: model.compactAt } : {}),
          ...(model.tags?.length ? { tags: model.tags } : {}),
          ...(model.prefer === undefined ? {} : { prefer: model.prefer }),
          ...(model.good_for?.length ? { good_for: model.good_for } : {}),
          ...(model.compatibleWith ? { compatible_with: model.compatibleWith } : {}),
          ...(model.contributor ? { contributor: true } : {}),
        })),
      }
    }
    // a model is compatible only with values its provider's options declare
    for (const value of (runner.options.model?.values ?? []) as Obj[]) {
      if (!value.compatible_with) continue
      const kept: Obj = {}
      for (const [option, allowed] of Object.entries(value.compatible_with as Record<string, string[]>)) {
        const declared = (runner.options[option]?.values as Obj[] | undefined)?.map((entry) => entry.value)
        if (declared) kept[option] = allowed.filter((item) => declared.includes(item))
      }
      if (Object.keys(kept).length) value.compatible_with = kept
      else delete value.compatible_with
    }
    if (!Object.keys(runner.options).length) delete runner.options
    const start = own.find(([, model]) => model.new_chat)?.[1]
      ?? own.find(([, model]) => model.id === defaults?.model)?.[1] ?? own[0]?.[1]
    if (defaults || start) runner.defaults = {
      ...defaults,
      ...(start && { model: start.id }),
      ...(start?.starts_at && { effort: start.starts_at }),
    }
    runners[name] = runner
  }
  for (const [name, model] of Object.entries(models)) {
    if (!runners[model.provider]) fail(modelLayers.get(name)!.at(-1)!, `provider \`${model.provider}\` is not in fleet.ts providers`)
  }

  const permissions: Obj = {}
  for (const [name, set] of Object.entries((plainFleet.permissions ?? {}) as Record<string, Obj>)) permissions[name] = { schema: 1, ...set }

  const agents: Obj = {}
  for (const [id, file] of files) {
    if (!id.startsWith('agents/')) continue
    const name = id.slice('agents/'.length)
    sources.add(file)
    const spec: AgentSpec = await load(file, 'agent')
    const instructionsFile = basename(file) === 'agent.ts' ? join(file, '..', 'instructions.md') : null
    const instructions = instructionsFile && existsSync(instructionsFile) ? readFileSync(instructionsFile, 'utf8') : ''
    if (instructionsFile && existsSync(instructionsFile)) sources.add(instructionsFile)
    const skillsDir = basename(file) === 'agent.ts' ? join(file, '..', 'skills') : null
    agents[name] = {
      file,
      definition: agentDefinition(name, file, spec, { ...repository?.models, ...models }),
      instructions,
      skills: skillsDir ? subdirs(skillsDir).map((skill) => join(skillsDir, skill)) : [],
    }
  }

  const hooks: Obj[] = []
  const plugins = []
  const folders = new Map<string, Map<string, string>>()
  for (const { name, file } of byFolder('plugins')) {
    sources.add(file)
    const [id, part] = name.split('/') as [string, string]
    if (!ID.test(id)) fail(file, 'invalid plugin id')
    if (!folders.has(id)) folders.set(id, new Map())
    folders.get(id)!.set(part, file)
  }
  const scriptNames = new Set(byFolder('scripts').map(script => script.name))
  for (const [id, parts] of folders) {
    const file = parts.get('plugin.ts') ?? fail(id, 'missing plugin.ts')
    const spec: PluginSpec = await load(file, 'plugin')
    const files = new Map([...parts].filter(([key]) => key !== 'plugin.ts').map(([key, path]) => [key, readFileSync(path, 'utf8')]))
    try {
      const { definition, kinds } = pluginDefinition(id, spec, files, scriptNames)
      const collect = spec.collect
      const every = collect && seconds(collect.every)
      const timeout = seconds(collect?.timeout ?? '1m')
      const stale = collect?.staleAfter ? seconds(collect.staleAfter) : (every ?? 0) * 2
      if (collect) {
        if (!every || !timeout || !stale) fail(file, 'collector durations must be positive')
        hooks.push({
          id: `plugin/${id}`, on: 'schedule', run: ['tm', 'plugin', 'run', id, '--publish'],
          ...hookOptions(collect),
          // the collector has its own deadline. leave time to publish a timeout heartbeat.
          timeout: `${timeout + 15}s`,
        })
      }
      plugins.push({
        file, timeout, kinds, env: collect?.env ?? {},
        definition: {
          ...definition, every: collect?.every, staleAfter: collect && `${stale}s`,
          machines: collect && (collect.machines?.length ? collect.machines : Object.keys(plainFleet.machines ?? {})),
        },
      })
    } catch (error) {
      fail(file, (error as Error).message)
    }
  }
  const automations: Obj = {}
  // every schedule this tree names, null for one it turns off
  const scheduled: Record<string, Obj | null> = {}
  for (const [name, layers] of schedules) {
    const shipped = join(roots[0]!, 'schedules', `${name}.ts`) === layers[0] && roots.length > 1
    let spec: (ScheduleSpec & Obj) | undefined
    let source = layers[0]!
    let enabledSource = source
    let enabled = true
    let metadata: Pick<ScheduleSpec, 'title' | 'description' | 'modelRuns'> = {}
    for (const file of layers) {
      sources.add(file)
      const mod = await import(pathToFileURL(file).href)
      const override = enabledMarker('schedule', file)
      if (mod.enabled !== undefined && typeof mod.enabled !== 'boolean') fail(file, 'exported enabled must be a boolean')
      if (mod.default !== undefined) {
        const next: ScheduleSpec & Obj = definition(file, 'schedule', mod.default)
        if (!next.always && !next.every && !next.cron) fail(file, 'a schedule needs every, cron or always')
        spec = next
        source = file
        metadata = { title: next.title ?? metadata.title, description: next.description ?? metadata.description, modelRuns: next.modelRuns ?? metadata.modelRuns }
      } else if (!spec || (mod.enabled === undefined && override === undefined)) {
        fail(file, 'a schedule override requires a previous definition and an enabled value')
      }
      enabled = override ?? mod.enabled ?? (mod.default === undefined ? enabled : true)
      enabledSource = file
    }
    if (!spec) continue
    if (shipped && metadata.title && metadata.description) {
      automations[name] = {
        title: metadata.title,
        description: metadata.description,
        model_runs: metadata.modelRuns ?? 'No model runs',
        enabled,
        source,
        enabled_source: enabledSource,
        every: spec.every,
        cron: spec.cron,
        machines: spec.machines,
        always: spec.always === true,
      }
    }
    const operation = spec.command ? { run: spec.command } : { module: source }
    const hook = { id: name, on: spec.always ? 'standing' : 'schedule', ...operation, ...hookOptions(spec) }
    scheduled[name] = enabled ? hook : null
    if (enabled && !repository) hooks.push(hook)
  }
  for (const { name, file } of byFolder('events')) {
    sources.add(file)
    const event = name.split('/')[0]!.replace(/-/g, '.')
    if (!EVENT_NAMES.has(event)) fail(file, `\`${event}\` is not an event; events are ${[...EVENT_NAMES].join(', ')}`)
    const spec: EventSpec & Obj = await load(file, 'event')
    const operation = spec.command ? { run: spec.command } : { module: file }
    hooks.push({ id: `event.${name.replace('/', '.')}`, on: event, ...operation, ...hookOptions(spec) })
  }

  const rules: Obj = {}
  let policy: Obj = {}
  for (const { name, file } of byFolder('rules')) {
    sources.add(file)
    const { decide, guards, [KIND as any]: _kind, ...data } = (await load(file, 'rule')) as RuleSpec<any> & Obj
    const gate = GATES[name]
    if (decide && gate) hooks.push({ id: `rule.${name}`, on: gate, module: file, required: true })
    else if (decide) rules[name] = file
    for (const guard of guards ?? []) {
      if (!gate) fail(file, 'guards belong in rules/tool-call.ts')
      const { on, ...fields } = guard
      hooks.push({ action: 'block', ...fields, on: on === 'after' ? 'tool.after' : gate })
    }
    for (const [section, value] of Object.entries(data)) {
      if (section in policy) fail(file, `policy section \`${section}\` is already set by another rule`)
      policy[section] = value
    }
  }
  if (prices.length && !policy.model_prices) policy.model_prices = prices

  const scripts: Obj = {}
  for (const { name, file } of byFolder('scripts')) {
    sources.add(file)
    scripts[name] = { file, definition: scriptDefinition(name, await load(file, 'script')) }
  }
  // `tm run <name>` must mean one thing
  const launchNames = new Set([...Object.keys(models), ...Object.keys(agents), ...Object.keys(plainFleet.sizes ?? {}), ...Object.keys(plainFleet.providers ?? {})])
  for (const name of Object.keys(scripts)) {
    if (launchNames.has(name)) fail((scripts[name] as Obj).file as string, `script \`${name}\` shares its name with a model, agent, size or provider, so \`tm run ${name}\` would be ambiguous; rename one`)
  }

  const channels: Obj = {}
  for (const { name, file } of byFolder('channels')) {
    sources.add(file)
    const { [KIND as any]: _kind, ...spec } = (await load(file, 'channel')) as ChannelSpec & Obj
    channels[name] = spec
  }

  const skills: Obj = {}
  for (const [id, dir] of files) if (id.startsWith('skills/')) skills[id.slice('skills/'.length)] = dir

  const instructions = files.get('instructions') ?? null
  if (instructions) sources.add(instructions)

  return {
    schema: 1,
    roots,
    machine,
    sources: [...sources].sort(),
    engine,
    transports: Object.fromEntries(Object.entries((plainFleet.transports ?? {}) as Record<string, Obj>).map(([name, transport]) => [name, { schema: 1, ...transport }])),
    runners,
    models: Object.fromEntries(Object.entries(listed).map(([name, model]) => {
      const { [KIND as any]: _kind, ...rest } = model as ModelSpec & Obj
      return [name, rest]
    })),
    permissions,
    agents,
    automations,
    schedules: scheduled,
    plugins,
    hooks,
    rules,
    policy,
    scripts,
    channels,
    skills,
    instructions,
  }
}

if (import.meta.main) {
  const { roots, machine, label, project, models } = parseArgs(process.argv.slice(2))
  try {
    if (project) roots.forEach(checkProject)
    const doc = await compile(roots, { id: machine, label }, project ? { models: JSON.parse(readFileSync(models, 'utf8')) } : undefined)
    process.stdout.write(JSON.stringify(doc))
  } catch (error) {
    if (error instanceof TreeError) {
      process.stderr.write(`${error.message}\n`)
      process.exit(2)
    }
    throw error
  }
}


// convert a pre-tree configuration into a tree.
//   bun migrate.ts config <legacy config dir> <out dir>
//   bun migrate.ts project <repository .team-machine> <out dir>
//   bun migrate.ts context <legacy context repo> <out dir>
// prints a JSON report: the legacy paths it consumed and the settings that stay
// on this machine (`settings.json`). principals stay where they are.
// engine YAML keeps its comments: fleet.ts imports it from fleet/*.yaml.
import { chmodSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { basename, dirname, join, relative } from 'node:path'

type Obj = { [key: string]: any }
// legacy folders the converter turns into tree definitions; everything else is data copied as is
const DEFINITIONS = ['engine.yaml', 'engine.d', 'runners', 'providers', 'permissions', 'profiles', 'workflows', 'hooks.yaml', 'hooks.d', 'config.yaml', 'defaults.yaml', 'history-backup.yaml', 'teams', 'services']
const yaml = (text: string): any => Bun.YAML.parse(text)
const read = (path: string) => readFileSync(path, 'utf8')
const isObject = (value: unknown): value is Obj => typeof value === 'object' && value !== null && !Array.isArray(value)
const isDir = (path: string) => existsSync(path) && statSync(path).isDirectory()

// history-backup.yaml overrode config.yaml pre-tree; omit overridden leaves from settings.json
function subtractObject(base: unknown, over: unknown): any {
  if (!isObject(base) || !isObject(over)) return undefined
  const out: Obj = {}
  for (const [key, value] of Object.entries(base)) {
    if (!(key in over)) {
      out[key] = value
      continue
    }
    const kept = subtractObject(value, over[key])
    if (kept !== undefined && (!isObject(kept) || Object.keys(kept).length > 0)) out[key] = kept
  }
  return out
}
const list = (dir: string) => (isDir(dir) ? readdirSync(dir).filter((name) => !name.startsWith('.')).sort() : [])
const ident = (name: string) => {
  const id = name.replace(/[^A-Za-z0-9]+(.)?/g, (_, c: string | undefined) => (c ? c.toUpperCase() : '')).replace(/^[0-9]/, '_$&')
  return ['default', 'import', 'export', 'new', 'class', 'function'].includes(id) ? `${id}_` : id
}
const literal = (value: unknown, indent = 0): string => JSON.stringify(value, null, 2).replace(/\n/g, '\n' + ' '.repeat(indent))

class Out {
  files = new Map<string, { data: string | Buffer; mode?: number }>()
  consumed = new Set<string>()
  constructor(readonly root: string) {}
  write(path: string, text: string, mode?: number) {
    if (this.files.has(path)) throw new Error(`two legacy inputs would write ${path}`)
    this.files.set(path, { data: text.endsWith('\n') ? text : text + '\n', mode })
  }
  /** a byte-exact copy that keeps the file's mode */
  copy(path: string, source: string) {
    if (this.files.has(path)) throw new Error(`two legacy inputs would write ${path}`)
    this.files.set(path, { data: readFileSync(source), mode: statSync(source).mode & 0o777 })
  }
  flush() {
    for (const [path, { data, mode }] of this.files) {
      mkdirSync(dirname(join(this.root, path)), { recursive: true })
      writeFileSync(join(this.root, path), data)
      if (mode !== undefined) chmodSync(join(this.root, path), mode)
    }
  }
}

/** remove `path` (a list of nested mapping keys) from YAML text, keeping every other line and comment */
export function removeYamlKey(text: string, path: string[]): string {
  const lines = text.split('\n')
  let indent = -1
  let depth = 0
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!
    const match = /^(\s*)([A-Za-z0-9_."-]+):(\s|$)/.exec(line)
    if (!match) continue
    const width = match[1]!.length
    const key = match[2]!.replace(/^"|"$/g, '')
    if (width <= indent) return text
    if (key !== path[depth] || (depth === 0 ? width !== 0 : width <= indent)) continue
    if (depth === path.length - 1) {
      let end = i + 1
      while (end < lines.length && (lines[end]!.trim() === '' || /^\s/.test(lines[end]!) && lines[end]!.search(/\S/) > width)) end++
      while (end > i + 1 && lines[end - 1]!.trim() === '') end--
      lines.splice(i, end - i)
      const removed = lines.join('\n')
      // a mapping left empty would read as null, which deletes what it merges over
      const parent = path.slice(0, -1)
      const left = parent.reduce<any>((value, step) => value?.[step], yaml(removed))
      return parent.length && (left === null || (typeof left === 'object' && !Object.keys(left).length)) ? removeYamlKey(removed, parent) : removed
    }
    indent = width
    depth++
  }
  return text
}

/** the comment lines directly above a YAML list item whose `value:` is `value`, and the ones inside it */
function itemComments(text: string, value: string): string[] {
  const lines = text.split('\n')
  const at = lines.findIndex((line) => new RegExp(`^\\s*- value: ["']?${value.replace(/[.]/g, '\\.')}["']?\\s*$`).test(line))
  if (at < 0) return []
  const indent = lines[at]!.search(/\S/)
  const out: string[] = []
  for (let i = at - 1; i >= 0 && /^\s*#/.test(lines[i]!) && lines[i]!.search(/\S/) === indent; i--) out.unshift(lines[i]!.trim())
  for (let i = at + 1; i < lines.length && (lines[i]!.search(/\S/) > indent || lines[i]!.trim() === ''); i++) {
    if (/^\s*#/.test(lines[i]!)) out.push(lines[i]!.trim())
  }
  return out.map((line) => line.replace(/^#\s?/, '// '))
}

// shipped scripts moved into the default tree
const SHIPPED: Record<string, string> = {
  'tasks/create.ts': 'rules/task-create',
  'tasks/authorize.ts': 'rules/task-update',
  'session/resume.ts': 'rules/session-resume',
  'tasks/notice.ts': 'recipes/task-notice',
  'tasks/floating-review.ts': 'recipes/floating-review',
  'session/idle-lead-wake.ts': 'recipes/idle-lead-wake',
  'sidecars/session-notes.ts': 'recipes/session-notes',
  'inbox/triage.ts': 'recipes/inbox-triage',
}
// the handler each shipped gate rule runs, and the arguments it runs it with
const SHIPPED_GATES: Record<string, { module: string; handler: string }> = {
  'tasks/create.ts': { module: 'rules/task-create', handler: 'decide' },
  'tasks/authorize.ts': { module: 'rules/task-update', handler: 'authorize' },
  'session/resume.ts': { module: 'rules/session-resume', handler: 'resume' },
}
const SHIPPED_GATE_DEFAULTS: Record<string, { script: string; args: string[] }> = {
  'task-create': { script: 'tasks/create.ts', args: ['max_children=20', 'group_hint=10'] },
  'task-update': { script: 'tasks/authorize.ts', args: ['max_children=20', 'group_hint=10'] },
  'task-slots': { script: 'tasks/authorize.ts', args: [] },
  'session-resume': { script: 'session/resume.ts', args: [] },
}
const GATES: Record<string, string> = {
  'task.create.before': 'task-create',
  'task.update.before': 'task-update',
  'task.slots.before': 'task-slots',
  'session.resume.before': 'session-resume',
}
// operations the legacy decide command answered, by the rule that answers them now
const DECISIONS: Record<string, string | null> = {
  placement: null,
  account: 'runner',
  window: null,
  governor: null,
  'fleet-idle': 'fleet_idle',
  'process-hygiene': 'process_hygiene',
  respawn: 'respawn_policy',
  'mail-delivery': 'mail_delivery',
  'runner-select': 'runner_select',
  'owner-status': 'owner_status',
}
const POLICY_FILES: Record<string, string> = {
  command_placement: 'tool-call',
  heavy_commands: 'tool-call',
  measurement: 'tool-call',
  budget: 'tool-call',
  privilege: 'launch',
  runner: 'launch',
  models: 'launch',
  model_prices: 'launch',
  mail: 'messages',
  owner_updates: 'messages',
  context_notice: 'messages',
}

/** where an old scripts/<path> lands in the tree: it stays put (schedules, runner
 * hooks and other scripts name it), except a top-level .ts file, which the tree
 * would read as a tree script */
const keptScript = (path: string) => (!path.includes('/') && path.endsWith('.ts') ? `lib/${path}` : `scripts/${path}`)

/** where a legacy `script:` hook path lives from a file in <tree>/<folder>/ */
function scriptImport(config: string, script: string, depth: number) {
  const up = '../'.repeat(depth)
  if (existsSync(join(config, 'scripts', script))) return `${up}${keptScript(script).replace(/\.ts$/, '')}`
  if (SHIPPED[script]) return `team-machine/defaults/${SHIPPED[script]}`
  if (script.startsWith('ops/')) return `team-machine/defaults/recipes/${basename(script, '.ts')}`
  if (script.startsWith('harness/')) return `team-machine/providers/${script.slice('harness/'.length).replace(/\.ts$/, '')}`
  throw new Error(`hook script ${script} is neither in scripts/ nor shipped`)
}

function hookSpec(hook: Obj) {
  const spec: Obj = {}
  for (const [from, to] of [['every', 'every'], ['cron', 'cron'], ['machines', 'machines'], ['timeout', 'timeout'], ['notify', 'notify'], ['notify_success', 'notifySuccess'], ['env', 'env'], ['cwd', 'cwd'], ['background', 'background']] as const) {
    if (hook[from] !== undefined) spec[to] = hook[from]
  }
  return spec
}

function convertHooks(config: string, out: Out) {
  const files = [join(config, 'hooks.yaml'), ...list(join(config, 'hooks.d')).filter((name) => name.endsWith('.yaml')).map((name) => join(config, 'hooks.d', name))]
  const guards: Obj[] = []
  const gates = new Map<string, Obj[]>()
  const policy: Record<string, Obj> = {}
  for (const file of files.filter(existsSync)) {
    out.consumed.add(file)
    const document = yaml(read(file)) ?? {}
    for (const [section, value] of Object.entries(document)) {
      if (section === 'hooks' || section === 'schema') continue
      const target = POLICY_FILES[section] ?? 'policy'
      policy[target] = { ...(policy[target] ?? {}), [section]: value }
    }
    for (const hook of document.hooks ?? []) {
      const id = String(hook.id)
      if (hook.action) {
        const { on, ...guard } = hook
        guards.push(on === 'tool.before' ? guard : { ...guard, on: on === 'tool.after' ? 'after' : on })
        continue
      }
      if (GATES[hook.on]) {
        gates.set(GATES[hook.on]!, [...(gates.get(GATES[hook.on]!) ?? []), hook])
        continue
      }
      if (hook.workflow) throw new Error(`hook ${id} runs workflow ${hook.workflow}; move it to a command by hand`)
      const always = hook.on === 'standing'
      const folder = always || hook.on === 'schedule' ? 'schedules' : `events/${String(hook.on).replace(/\./g, '-')}`
      const depth = folder.split('/').length
      const spec = hookSpec(hook)
      const body: string[] = []
      let head = "import { defineSchedule } from 'team-machine'\n"
      if (hook.run) {
        spec.command = hook.run
      } else if (hook.script) {
        head += `import script from '${scriptImport(config, hook.script, depth)}'\n`
        body.push(always
          ? `  run: (ctx) => script({ ...ctx, args: ${literal(hook.args ?? [])} } as never),`
          : `  run: (ctx, event) => script({ ...ctx, event, args: ${literal(hook.args ?? [], 2)} } as never),`)
      }
      if (always) spec.always = true
      if (folder === 'schedules') {
        const fields = literal(spec, 0).slice(1, -1).trim()
        out.write(`schedules/${id}.ts`, `${head}\nexport default defineSchedule({\n  ${fields}${fields ? ',\n' : ''}${body.join('\n')}\n})`)
      } else {
        const fields = literal(spec, 0).slice(1, -1).trim()
        out.write(`${folder}/${id}.ts`, `${head.replace('defineSchedule', 'defineEvent')}\nexport default defineEvent({\n  ${fields}${fields ? ',\n' : ''}${body.join('\n')}\n})`)
      }
    }
  }
  for (const [rule, hooks] of gates) {
    // the fleet's gate is the shipped rule as it ships: the default applies
    const shipped = SHIPPED_GATE_DEFAULTS[rule]
    if (
      hooks.length === 1 && shipped && hooks[0]!.script === shipped.script &&
      !existsSync(join(config, 'scripts', shipped.script)) &&
      JSON.stringify(hooks[0]!.args ?? []) === JSON.stringify(shipped.args)
    ) continue
    const imports = hooks.flatMap((hook, index) => {
      if (!hook.script) return []
      const handler = !existsSync(join(config, 'scripts', hook.script)) && SHIPPED_GATES[hook.script]
      return [handler
        ? `import { ${handler.handler} as gate${index} } from 'team-machine/defaults/${handler.module}'`
        : `import gate${index} from '${scriptImport(config, hook.script, 1)}'`]
    })
    const calls = hooks.map((hook, index) => (hook.script
      ? `gate${index}({ event, args: ${literal(hook.args ?? [])}, ctx } as never)`
      : `command(${literal(hook.run)}, event)`))
    const runsCommands = hooks.some((hook) => !hook.script)
    out.write(`rules/${rule}.ts`, `import { defineRule } from 'team-machine'
${imports.join('\n')}
${runsCommands ? `
// a command gate reads the event on stdin and answers with JSON on stdout
async function command(argv: string[], event: unknown) {
  const child = Bun.spawn(argv, { stdin: new Blob([JSON.stringify(event)]), stdout: 'pipe' })
  const text = (await new Response(child.stdout).text()).trim()
  await child.exited
  return text ? JSON.parse(text) : undefined
}
` : ''}
// the first gate that does not allow decides
export default defineRule<'${rule}'>(async (ctx, event) => {
  for (const reply of [${calls.join(', ')}]) {
    const answer = await reply
    if (answer && answer.decision && answer.decision !== 'allow') return answer
  }
  return { decision: 'allow' }
})`)
  }
  if (guards.length || policy['tool-call']) {
    out.write('rules/tool-call.ts', `// guards the engine matches on every agent tool call, and the command policy it enforces.
import { defineRule } from 'team-machine'

export default defineRule<'tool-call'>(${literal({ guards, ...(policy['tool-call'] ?? {}) })})`)
  }
  for (const [name, sections] of Object.entries(policy)) {
    if (name === 'tool-call') continue
    out.write(`rules/${name}.ts`, `// policy the engine enforces natively.
import { defineRule } from 'team-machine'

export default defineRule(${literal(sections)})`)
  }
}

function convertAgents(config: string, out: Out, models: Record<string, Obj>) {
  const dir = isDir(join(config, 'profiles')) ? join(config, 'profiles') : join(config, 'agents')
  for (const id of list(dir)) {
    const file = isDir(join(dir, id)) ? [join(dir, id, 'profile.md'), join(dir, id, 'agent.md')].find(existsSync) : undefined
    if (!file) continue
    out.consumed.add(join(dir, id))
    const raw = read(file)
    const end = raw.indexOf('\n---', 4)
    const front = raw.slice(4, end)
    const body = raw.slice(end + 4).replace(/^\n+/, '')
    const d = yaml(front) ?? {}
    const runnerModel = d.runner && d.options?.model ? Object.entries(models).find(([, model]) => model.provider === d.runner && model.id === d.options.model)?.[0] : undefined
    const options = { ...(d.options ?? {}) }
    const compactAt = options.compact_at
    delete options.compact_at
    if (runnerModel) delete options.model
    const spec: Obj = {}
    if (d.description) spec.description = d.description
    if (runnerModel) spec.model = runnerModel
    else if (d.runners?.length) spec.model = d.runners.length === 1 ? d.runners[0] : d.runners
    else if (d.runner) spec.model = d.runner
    else if (d.who?.length) spec.model = d.who
    if (d.group) spec.size = d.group
    if (d.effort_level) spec.effort = d.effort_level
    spec.permissions = String(d.permissions ?? 'global:worker').replace(/^global:/, '')
    if (d.account) spec.account = d.account
    if (d.account_pool || d.account_strategy) spec.accounts = { ...(d.account_pool ? { pool: d.account_pool } : {}), ...(d.account_strategy ? { strategy: String(d.account_strategy).replace(/_/g, '-') } : {}) }
    if (d.parent) spec.parent = d.parent
    const life = d.lifecycle ?? {}
    if (life.activation && life.activation !== 'manual') spec.start = life.activation
    if (life.start === 'proactive') spec.proactive = true
    if (life.restart && life.restart !== 'never') spec.restart = life.restart
    if (life['idle-restart']) spec.idleRestart = life['idle-restart']
    if (life.placement && life.placement !== 'project') spec.scope = life.placement
    if (life.auto_reap) spec.reap = true
    const workspace = d.workspace?.kind === 'path' ? { path: d.workspace.path } : d.workspace?.kind ?? 'project'
    if (workspace !== 'project') spec.workspace = workspace
    if (life.project_activity !== undefined && life.project_activity !== (workspace === 'project')) spec.projectActivity = life.project_activity
    if (d.spawn_parenting && d.spawn_parenting !== 'owned') spec.children = d.spawn_parenting
    if (d.isolation === 'read-only') spec.readOnly = true
    const sidecars = d.sidecars ?? d.summarizer
    if (sidecars !== undefined) spec.sidecars = sidecars
    if (d.inbox) spec.inbox = { ...d.inbox, ...(d.inbox.release ? { release: String(d.inbox.release).replace('_', '-') } : {}) }
    if (compactAt) spec.compactAt = Number(compactAt)
    const presentation = d.presentation ?? {}
    if (presentation.label && presentation.label !== id) spec.label = presentation.label
    if (presentation.icon) spec.icon = presentation.icon
    spec.menu = !!presentation.create_session
    if (presentation.pinned !== undefined) spec.pinned = presentation.pinned
    if (presentation.parked) spec.parked = true
    if (Object.keys(options).length) spec.options = options
    const comments = front.split('\n').filter((line) => /^\s*#/.test(line)).map((line) => line.trim().replace(/^#\s?/, '// '))
    out.write(`agents/${id}/agent.ts`, `${comments.length ? comments.join('\n') + '\n' : ''}import { defineAgent } from 'team-machine'\n\nexport default defineAgent(${literal(spec)})`)
    if (body.trim()) out.write(`agents/${id}/instructions.md`, body)
    if (isDir(join(dir, id, 'skills'))) {
      for (const skill of list(join(dir, id, 'skills'))) copyTree(join(dir, id, 'skills', skill), `agents/${id}/skills/${skill}`, out)
    }
  }
}

function copyTree(from: string, to: string, out: Out) {
  if (isDir(from)) {
    for (const name of list(from)) copyTree(join(from, name), `${to}/${name}`, out)
  } else {
    out.write(to, read(from))
  }
}

function convertCommands(config: string, out: Out, slotsWorkflow: string | undefined) {
  for (const id of list(join(config, 'workflows'))) {
    const dir = join(config, 'workflows', id)
    if (!existsSync(join(dir, 'workflow.yaml'))) continue
    out.consumed.add(dir)
    const definition = yaml(read(join(dir, 'workflow.yaml')))
    const script = [join(dir, 'workflow.ts'), join(dir, 'workflow.js')].find(existsSync)!
    const body = read(script).replace(/\n+$/, '').split('\n').map((line) => (line ? '    ' + line : line)).join('\n')
    if (id === slotsWorkflow) {
      out.copy('lib/slot-continuation.ts', join(import.meta.dir, '..', 'defaults', 'lib', 'slot-continuation.ts'))
      out.write('rules/staffing.ts', `// lane staffing, converted from the ${id} workflow
import { defineRule } from 'team-machine'
import { continueSlotWorker } from '../lib/slot-continuation'

const staff = (slots: any) => {
  return (() => {
${body}
  })()
}

// a finishing worker asks what it continues on; everything else asks for the lane's plan
export default defineRule<'staffing'>((_ctx, request: any) =>
  request.finishing ? continueSlotWorker(request, staff) : staff(request),
)`)
      continue
    }
    const context = definition.context ?? {}
    const spec: Obj = { title: definition.title }
    if (definition.description) spec.description = definition.description
    if (definition.menu) spec.menu = definition.menu
    const needs: Obj = {}
    if (context.session && context.session !== 'none') needs.session = context.session
    if (context.summary && context.summary !== 'none') needs.summary = context.summary
    if (context.recent_output_lines) needs.recentOutputLines = context.recent_output_lines
    if (context.composer_text && context.composer_text !== 'none') needs.composerText = context.composer_text
    if (Object.keys(needs).length) spec.needs = needs
    if (definition.arguments) spec.arguments = definition.arguments
    if (definition.limits) {
      const limits = definition.limits
      spec.limits = {
        ...(limits.max_concurrent_agents !== undefined ? { maxConcurrentAgents: limits.max_concurrent_agents } : {}),
        ...(limits.max_total_agents !== undefined ? { maxTotalAgents: limits.max_total_agents } : {}),
        ...(limits.timeout_seconds ? { timeout: `${limits.timeout_seconds}s` } : {}),
        ...(limits.exclusive && limits.exclusive !== 'none' ? { exclusive: limits.exclusive } : {}),
      }
    }
    if (definition.allowed_worker_selectors?.length) {
      spec.workers = definition.allowed_worker_selectors.map((selector: Obj) => ({
        ...(selector.group ? { size: selector.group } : {}),
        ...(selector.profile ?? selector.agent ? { agent: selector.profile ?? selector.agent } : {}),
        ...(selector.permissions ? { permissions: String(selector.permissions).replace(/^global:/, '') } : {}),
        ...(selector.who ? { who: selector.who } : {}),
      }))
    }
    if (definition.host_calls?.length) spec.hostCalls = definition.host_calls
    const fields = literal(spec).slice(1, -1).trim()
    out.write(`scripts/${id}.ts`, `import { defineScript } from 'team-machine'

export default defineScript({
  ${fields},
  async run(_ctx, script) {
    const workflow = { source: script.source, run: script.run, args: script.args }
    const { args, agent, sh, readFile, writeFile, git, log } = script
    return await (async () => {
${body.replace(/^/gm, '  ')}
    })()
  },
})`)
  }
}

/** a model's file name: the name the size ladders and effort levels already use */
function modelName(value: string, known: Set<string>) {
  const parts = value.replace(/[/\\]/g, '-').split('-')
  for (let length = parts.length; length > 0; length--) {
    for (let start = 0; start + length <= parts.length; start++) {
      const candidate = parts.slice(start, start + length).join('-')
      if (known.has(candidate)) return candidate
    }
  }
  return parts.join('-')
}

function knownNames(settings: Obj[]) {
  const known = new Set<string>()
  for (const part of settings) {
    for (const name of Object.keys(part.effort_levels ?? {})) known.add(name)
    for (const group of Object.values(part.runner_groups ?? {}) as any[]) {
      for (const member of Array.isArray(group) ? group : group.who) known.add(String(member))
    }
  }
  return known
}

/** the models the default tree ships, by file name */
async function shippedModels() {
  const dir = join(import.meta.dir, '..', 'defaults', 'models')
  return Promise.all(list(dir).filter((file) => file.endsWith('.ts') && !file.endsWith('.test.ts')).map(async (file) => {
    const model = (await import(join(dir, file))).default as Obj
    return { name: file.replace(/\.ts$/, ''), provider: model.provider as string, id: model.id as string }
  }))
}

export async function convertConfig(config: string, outRoot: string, extraSettings: { name: string; text: string; machine?: string }[] = [], project = false) {
  const out = new Out(outRoot)
  const imports: string[] = []
  const settingNames: string[] = []
  const settingParts: Obj[] = []
  let slotsWorkflow: string | undefined
  const machineSettings: Record<string, string[]> = {}
  const addSetting = (name: string, text: string, machine?: string) => {
    let cleaned = removeYamlKey(removeYamlKey(removeYamlKey(text, ['launch', 'decide_command']), ['tasks', 'slots_workflow']), ['schema'])
    const parsed = yaml(text) ?? {}
    if (parsed.tasks?.slots_workflow) slotsWorkflow = String(parsed.tasks.slots_workflow).replace(/^global:/, '')
    if (parsed.launch?.decide_command) decideCommand = parsed.launch.decide_command
    settingParts.push(parsed)
    // a file that held only its schema line (and comments) has no settings left
    if (!Object.keys(yaml(cleaned) ?? {}).length) return
    const variable = ident(`${machine ? machine + '-' : ''}${name}`)
    out.write(`fleet/${machine ? machine + '/' : ''}${name}.yaml`, cleaned)
    imports.push(`import ${variable} from './fleet/${machine ? machine + '/' : ''}${name}.yaml'`)
    if (machine) machineSettings[machine] = [...(machineSettings[machine] ?? []), variable]
    else settingNames.push(variable)
  }
  let decideCommand: string[] | undefined
  for (const [name, file] of [['defaults', 'defaults.yaml'], ['engine', 'engine.yaml']] as const) {
    if (existsSync(join(config, file))) {
      out.consumed.add(join(config, file))
      addSetting(name, read(join(config, file)))
    }
  }
  for (const name of list(join(config, 'engine.d')).filter((file) => file.endsWith('.yaml'))) {
    out.consumed.add(join(config, 'engine.d', name))
    if (name === '99-context-accounts.yaml') {
      const registry = yaml(read(join(config, 'engine.d', name)))
      out.write('fleet.json', JSON.stringify({ accounts: registry?.accounts ?? {} }, null, 2))
      continue
    }
    addSetting(name.replace(/\.yaml$/, ''), read(join(config, 'engine.d', name)))
  }
  let historyBackup: unknown = null
  if (existsSync(join(config, 'history-backup.yaml'))) {
    const text = read(join(config, 'history-backup.yaml'))
    historyBackup = yaml(text) ?? null
    out.consumed.add(join(config, 'history-backup.yaml'))
    addSetting('history-backup', text)
  }
  for (const extra of extraSettings) addSetting(extra.name, extra.text, extra.machine)

  // providers keep their YAML minus the model list, which becomes models/
  const known = knownNames(settingParts)
  const shipped = await shippedModels()
  const models: Record<string, Obj> = {}
  const providerNames: string[] = []
  for (const file of list(join(config, 'runners')).filter((name) => name.endsWith('.yaml'))) {
    const name = file.replace(/\.yaml$/, '')
    const path = join(config, 'runners', file)
    out.consumed.add(path)
    const text = read(path)
    const runner = yaml(text)
    for (const value of runner.options?.model?.values ?? []) {
      // the shipped model with this provider and id is the same model: override it in place
      let short = shipped.find((model) => model.provider === name && model.id === String(value.value))?.name ?? modelName(String(value.value), known)
      if (models[short]) short = String(value.value).replace(/[/\\]/g, '-')
      if (models[short]) short = `${name}-${short}`
      const model: Obj = { provider: name, id: String(value.value) }
      if (value.label) model.label = value.label
      if (value.compact_at) model.compactAt = Number(value.compact_at)
      if (value.tags?.length) model.tags = value.tags
      if (value.prefer !== undefined) model.prefer = value.prefer
      if (value.good_for?.length) model.good_for = value.good_for
      if (value.compatible_with) model.compatibleWith = value.compatible_with
      if (value.contributor) model.contributor = true
      models[short] = model
      const comments = itemComments(text, String(value.value))
      out.write(`models/${short}.ts`, `${comments.length ? comments.join('\n') + '\n' : ''}import { defineModel } from 'team-machine'\n\nexport default defineModel(${literal(model)})`)
    }
    // a listed model becomes a model file; a free-form model option stays on the provider
    const listed = Array.isArray(runner.options?.model?.values)
    out.write(`fleet/providers/${file}`, removeYamlKey(listed ? removeYamlKey(text, ['options', 'model']) : text, ['schema']))
    imports.push(`import ${ident('provider-' + name)} from './fleet/providers/${file}'`)
    providerNames.push(name)
  }
  const transports: string[] = []
  for (const file of list(join(config, 'providers')).filter((name) => name.endsWith('.yaml'))) {
    out.consumed.add(join(config, 'providers', file))
    out.write(`fleet/transports/${file}`, removeYamlKey(read(join(config, 'providers', file)), ['schema']))
    imports.push(`import ${ident('transport-' + file.replace(/\.yaml$/, ''))} from './fleet/transports/${file}'`)
    transports.push(file.replace(/\.yaml$/, ''))
  }
  const permissions: string[] = []
  for (const file of list(join(config, 'permissions')).filter((name) => /^[a-z0-9-]+\.yaml$/.test(name))) {
    out.consumed.add(join(config, 'permissions', file))
    out.write(`fleet/permissions/${file}`, removeYamlKey(read(join(config, 'permissions', file)), ['schema']))
    imports.push(`import ${ident('permissions-' + file.replace(/\.yaml$/, ''))} from './fleet/permissions/${file}'`)
    permissions.push(file.replace(/\.yaml$/, ''))
  }

  const entries = (names: string[], prefix: string) => names.map((name) => `    ${JSON.stringify(name)}: ${ident(prefix + name)},`).join('\n')
  const machines = Object.entries(machineSettings).map(([label, parts]) => `    ${JSON.stringify(label)}: { settings: [${parts.join(', ')}] },`).join('\n')
  if (settingNames.length || providerNames.length || transports.length || permissions.length || machines) out.write('fleet.ts', `// converted from engine.yaml, engine.d, runners, providers and permissions; the
// imported YAML keeps every comment. inline a file here whenever that reads better.
import { defineFleet } from 'team-machine'
${imports.join('\n')}

export default defineFleet({
  settings: [${settingNames.join(', ')}],${machines ? `\n  machines: {\n${machines}\n  },` : ''}
  providers: {
${entries(providerNames, 'provider-')}
  },${transports.length ? `\n  transports: {\n${entries(transports, 'transport-')}\n  },` : ''}${permissions.length ? `\n  permissions: {\n${entries(permissions, 'permissions-')}\n  },` : ''}
})`)

  convertAgents(config, out, models)
  convertCommands(config, out, slotsWorkflow)
  convertHooks(config, out)
  if (decideCommand) convertDecideCommand(config, decideCommand, out)

  // user scripts keep their paths (see keptScript); dropping defineHook, an
  // identity, keeps them runnable. type imports from @teammachine/* vanish at
  // runtime and stay as they are.
  for (const file of walk(join(config, 'scripts'))) {
    const kept = keptScript(relative(join(config, 'scripts'), file))
    const text = /\.(ts|js|mjs)$/.test(file) ? read(file) : ''
    const rewritten = text
      .replace(/import\s*\{\s*defineHook\s*\}\s*from\s*['"]@teammachine\/scripts['"]\s*\n?/g, '')
      .replace(/import\s*\{\s*defineHook,\s*/g, 'import { ')
      .replace(/,\s*defineHook\s*\}/g, ' }')
      .replace(/export default defineHook\(/g, 'export default (')
    // the context repository still owns most of these files: unchanged ones stay byte-exact
    if (rewritten === text) out.copy(kept, file)
    else out.write(kept, rewritten, statSync(file).mode & 0o777)
  }

  // a repository keeps its checkout config.yaml; a machine's becomes settings.json
  const rawLocal = !project && existsSync(join(config, 'config.yaml')) ? yaml(read(join(config, 'config.yaml'))) ?? {} : {}
  const local = isObject(historyBackup) ? subtractObject(rawLocal, historyBackup) ?? {} : rawLocal
  if (!project && existsSync(join(config, 'config.yaml'))) out.consumed.add(join(config, 'config.yaml'))
  for (const dead of ['teams', 'services', 'hooks.yaml', 'hooks.d']) if (existsSync(join(config, dead))) out.consumed.add(join(config, dead))
  out.flush()
  return {
    consumed: [...out.consumed].map((path) => relative(config, path)).sort(),
    written: [...out.files.keys()].sort(),
    local,
  }
}

function walk(dir: string): string[] {
  return list(dir).flatMap((name) => (isDir(join(dir, name)) ? (name === 'node_modules' ? [] : walk(join(dir, name))) : [join(dir, name)]))
}

function convertDecideCommand(config: string, argv: string[], out: Out) {
  if (argv.length === 1 && argv[0] === 'script:policy/decide.ts') {
    // the shipped dispatcher: the default rules already answer, except a per-domain override
    for (const [rule, file] of Object.entries({ placement: 'placement', window: 'window', governor: 'governor', 'fleet-idle': 'fleet-idle', 'mail-delivery': 'mail-delivery', respawn: 'respawn', 'runner-select': 'runner-select', 'owner-status': 'owner-status' })) {
      const override = join(config, 'scripts', 'policy', `${file}.ts`)
      if (!existsSync(override)) continue
      const exported = { placement: 'decidePlacement(ctx.state as never, request as never)', window: "request.operation === 'window' ? policy.decideWindow(ctx.state as never, request as never) : policy.decideWindowBackground(ctx.state as never, request as never)", governor: 'decideGovernor(ctx.state as never)', 'fleet-idle': 'decideFleetIdle(ctx.state as never)', 'mail-delivery': 'decideMailDelivery(ctx.state as never, request as never)', respawn: 'decideRespawnPolicy(ctx.state as never, request as never)', 'runner-select': 'decideRunnerSelect(request as never)', 'owner-status': 'decideOwnerStatus(ctx.state as never)' }[rule]!
      out.write(`rules/${rule}.ts`, `import { defineRule } from 'team-machine'
import * as policy from '../lib/policy/${file}'

export default defineRule((ctx, request) => ${exported.includes('policy.') ? exported : 'policy.' + exported})`)
    }
    return
  }
  out.write('lib/decide-command.ts', `// the decide command this fleet used before rules: every rule below asks it,
// exactly as the engine did, until the decisions move into the rule files.
import { spawnSync } from 'node:child_process'
import { dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

// {tree} is the tree holding this file, so a tree read from anywhere runs its own copy
export const command: string[] = ${literal(argv.map((arg) => arg.replace(/[^\s"'=]*(?:\bconfig|\$config|\{config\})\/scripts\/([^\s"']+)/g, (_, path: string) => `{tree}/${keptScript(path)}`)))}

export function decide(state: unknown, request: unknown) {
  const tree = dirname(dirname(fileURLToPath(import.meta.url)))
  const [program, ...args] = command.map((arg) => arg.replaceAll('{tree}', tree))
  const result = spawnSync(program!, args, { input: JSON.stringify({ state, request }), encoding: 'utf8', maxBuffer: 64 << 20 })
  if (result.status !== 0) throw new Error(\`decide command failed (\${result.status}): \${result.stderr.trim()}\`)
  return JSON.parse(result.stdout)
}
`)
  for (const [rule, operation] of Object.entries(DECISIONS)) {
    // a decide command answered these two by calling the shipped policy (TM_DEFAULT_SCRIPTS, gone with it)
    if (rule === 'runner-select' || rule === 'owner-status') {
      out.write(`rules/${rule}.ts`, `export { default } from 'team-machine/defaults/rules/${rule}'`)
      continue
    }
    const request = operation ? `{ ...(request as object), operation: '${operation}' }` : 'request'
    const body = rule === 'process-hygiene'
      ? `'subject' in request ? decide(ctx.state, ${request}) : shipped.decide!(ctx, request)`
      : `decide(ctx.state, ${request})`
    out.write(`rules/${rule}.ts`, `import { defineRule } from 'team-machine'
${rule === 'process-hygiene' ? "import shipped from 'team-machine/defaults/rules/process-hygiene'\n" : ''}import { decide } from '../lib/decide-command'

export default defineRule<'${rule}'>((ctx, request) => ${body})`)
  }
}

/** a pre-tree context repository: its sets and bundles flattened into one config, then converted */
export async function convertContext(repo: string, outRoot: string) {
  const staging = join(outRoot, '.legacy-config')
  mkdirSync(staging, { recursive: true })
  const machines = Object.fromEntries(list(join(repo, 'machines')).map((file) => {
    const text = read(join(repo, 'machines', file))
    const label = /^label\s*=\s*"([^"]+)"/m.exec(text)?.[1] ?? basename(file, '.toml')
    const sets = JSON.parse(/^sets\s*=\s*(\[[^\]]*\])/m.exec(text)?.[1] ?? '[]') as string[]
    return [basename(file, '.toml'), { label, sets }]
  }))
  const parseSet = (name: string) => {
    const text = read(join(repo, 'sets', `${name}.toml`))
    const array = (key: string) => {
      const match = new RegExp(`^${key}\\s*=\\s*(\\[[\\s\\S]*?\\])\\s*$`, 'm').exec(text)
      if (!match) return []
      return Function(`return ${match[1]!.replace(/\{\s*source\s*=\s*("[^"]*")\s*,\s*destination\s*=\s*("[^"]*")\s*\}/g, '{source:$1,destination:$2}')}`)() as any[]
    }
    return { prompts: array('prompts'), skills: array('skills'), profiles: array('profiles'), workflows: array('workflows'), config: array('config') }
  }
  const base = parseSet('base')
  const copyConfig = (item: any, into: string) => {
    if (typeof item === 'string') cpSync(join(repo, 'config', item), into, { recursive: true })
    else {
      mkdirSync(dirname(join(into, item.destination)), { recursive: true })
      cpSync(join(repo, item.source), join(into, item.destination))
    }
  }
  for (const item of base.config) copyConfig(item, staging)
  if (existsSync(join(repo, 'config', 'account-registry.yaml'))) {
    mkdirSync(join(staging, 'engine.d'), { recursive: true })
    cpSync(join(repo, 'config', 'account-registry.yaml'), join(staging, 'engine.d', '99-context-accounts.yaml'))
  }
  for (const id of base.profiles) cpSync(join(repo, 'profiles', id), join(staging, 'profiles', id), { recursive: true })
  for (const id of base.workflows) cpSync(join(repo, 'workflows', id), join(staging, 'workflows', id), { recursive: true })
  // other sets: engine fragments become that machine's settings and definitions ship to all;
  // a data file lands in machines/<label>/, since another machine may hold a different copy
  const extra: { name: string; text: string; machine?: string }[] = []
  const scoped: { label: string; destination: string; source: string }[] = []
  const files = (path: string, prefix = ''): [string, string][] =>
    isDir(path) ? list(path).flatMap((name) => files(join(path, name), prefix ? `${prefix}/${name}` : name)) : [[prefix, path]]
  for (const [, machine] of Object.entries(machines) as [string, { label: string; sets: string[] }][]) {
    for (const set of machine.sets.filter((name) => name !== 'base')) {
      if (!existsSync(join(repo, 'sets', `${set}.toml`))) continue
      for (const item of parseSet(set).config) {
        const destination = typeof item === 'string' ? item : item.destination
        if (typeof item !== 'string' && /^engine\.d\/.*\.yaml$/.test(destination)) {
          extra.push({ name: basename(destination, '.yaml'), text: read(join(repo, item.source)), machine: machine.label })
          continue
        }
        if (typeof item !== 'string' && /^(principals|hooks\.d)\//.test(destination)) continue
        const entries: [string, string][] = typeof item === 'string' ? files(join(repo, 'config', item)) : [[item.destination, join(repo, item.source)]]
        for (const [file, source] of entries) {
          if (DEFINITIONS.includes(file.split('/')[0]!)) {
            mkdirSync(dirname(join(staging, file)), { recursive: true })
            cpSync(source, join(staging, file))
          } else scoped.push({ label: machine.label, destination: file, source })
        }
      }
    }
  }
  const report = await convertConfig(staging, outRoot, extra)
  if (existsSync(join(repo, 'prompts', 'global.md'))) cpSync(join(repo, 'prompts', 'global.md'), join(outRoot, 'instructions.md'))
  for (const skill of list(join(repo, 'skills'))) cpSync(join(repo, 'skills', skill), join(outRoot, 'skills', skill), { recursive: true })
  if (isDir(join(repo, 'accounts'))) cpSync(join(repo, 'accounts'), join(outRoot, 'accounts'), { recursive: true, force: false })
  // data the engine and scripts read stays where it was
  for (const name of list(staging)) {
    if (DEFINITIONS.includes(name)) continue
    cpSync(join(staging, name), join(outRoot, name), { recursive: true, force: false })
  }
  // a shared file some machine replaces moves into machines/<label>/ for every base machine,
  // so no machine sees two copies at one path
  const bases = Object.values(machines).filter((machine) => machine.sets.includes('base')).map((machine) => machine.label)
  for (const { label, destination, source } of scoped) {
    const shared = join(outRoot, destination)
    if (existsSync(shared) && readFileSync(shared).equals(readFileSync(source))) continue
    if (existsSync(shared)) {
      for (const base of bases.filter((base) => !scoped.some((file) => file.label === base && file.destination === destination))) {
        mkdirSync(dirname(join(outRoot, 'machines', base, destination)), { recursive: true })
        cpSync(shared, join(outRoot, 'machines', base, destination))
      }
      rmSync(shared)
    }
    mkdirSync(dirname(join(outRoot, 'machines', label, destination)), { recursive: true })
    cpSync(source, join(outRoot, 'machines', label, destination))
  }
  return { ...report, machines }
}

if (import.meta.main) {
  const [mode, from, to] = process.argv.slice(2)
  if (!from || !to || !['config', 'project', 'context'].includes(mode ?? '')) {
    process.stderr.write('usage: bun migrate.ts config|project|context <from> <to>\n')
    process.exit(2)
  }
  const report = await (mode === 'context' ? convertContext(from, to) : convertConfig(from, to, [], mode === 'project'))
  process.stdout.write(JSON.stringify(report))
}

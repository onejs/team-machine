import { execFile } from 'node:child_process'
import { mkdir, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import type { HookScript } from 'team-machine'

interface Task {
  id: string
  title: string
  project?: string
  parent_id?: string
  body?: string
  priority?: number
  labels?: string[]
  created_at: number
  extra?: { created_by?: string }
}

export interface FloatingReviewAnswer {
  keep: string[]
  drop: string[]
  postCancelNote: boolean
  note?: string
}

const RECENT_WINDOW_MS = 48 * 3_600_000

const run = promisify(execFile)
const tm = async (...args: string[]) => (await run('tm', args, { maxBuffer: 64 * 1024 * 1024 })).stdout
const taskList = async (...args: string[]): Promise<Task[]> =>
  JSON.parse(await tm('task', 'list', '--all-projects', '--json', ...args))

function shorten(text: string, max: number) {
  const line = text.replace(/\s+/g, ' ').trim()
  if (line.length <= max) return line
  const boundary = line.lastIndexOf(' ', max)
  return `${line.slice(0, boundary > max / 2 ? boundary : max).trimEnd()}…`
}

function escapeAttr(text: string) {
  return text.replace(/\s+/g, ' ').replace(/["\\]/g, "'").replace(/[<>]/g, '').trim()
}

function rationale(task: Task) {
  const lines = (task.body ?? '').replace(/```[\s\S]*?```/g, '').split('\n')
    .map(line => line.trim().replace(/^([-*+]|>)\s+/, ''))
    .filter(line => line && !line.startsWith('#') && !line.endsWith(':') && line !== task.title)
  const heading = /^(Goal|Context|Problem|Rationale|Reason|Why):\s*/i
  const preferred = lines.find(line => heading.test(line))
  const sentences = (preferred ? [preferred.replace(heading, '')] : lines)
    .flatMap(line => line.replace(/^(RAN|TESTED|INFERRED|GUESSED)\b[:\s]+/, '').split(/(?<=[.!?])\s+/))
  const reason = sentences.find(line => !/^(evidence\b|receipt\b|from audit\b|starts after\b|w-\w+\b|on \S+(?:,| in\b)|tm (exec|run)\b)/i.test(line))
  return reason ? shorten(reason, 160) : 'No rationale filed.'
}

function suggestedLane(task: Task): string | undefined {
  const labeled = task.labels?.find(label => label.startsWith('lane:'))
  return labeled ? labeled.slice('lane:'.length) : undefined
}

function defaultKeep(task: Task, now: number): boolean {
  if ((task.priority ?? 0) >= 3) return true
  if (task.created_at > 0 && now - task.created_at <= RECENT_WINDOW_MS) return true
  return false
}

export function parseFloatingReviewAnswer(
  answerData: unknown,
  candidateIds: readonly string[],
): FloatingReviewAnswer | null {
  if (!answerData || typeof answerData !== 'object') return null
  const record = answerData as Record<string, unknown>
  if (record.version !== 1 || !record.answers || typeof record.answers !== 'object') return null
  const answers = record.answers as Record<string, unknown>
  const rawKeep = Array.isArray(answers.keep)
    ? answers.keep.filter((entry): entry is string => typeof entry === 'string')
    : []
  const keepSet = new Set(rawKeep)
  const keep = candidateIds.filter(id => keepSet.has(id))
  const drop = candidateIds.filter(id => !keepSet.has(id))
  const postCancelNote = answers['cancel-note'] !== false
  const note = typeof record.note === 'string' && record.note.trim() ? record.note.trim() : undefined
  return { keep, drop, postCancelNote, note }
}

async function collect(args: string[], now: number) {
  const repositories = new Map<string, string>()
  for (const mapping of args) {
    const separator = mapping.indexOf('=')
    if (separator <= 0 || separator === mapping.length - 1) {
      throw new Error(`Expected a project mapping like project-id=Repo name, got ${mapping}`)
    }
    repositories.set(mapping.slice(0, separator), mapping.slice(separator + 1))
  }

  const open = await taskList('--bodies')
  const openIds = new Set(open.map(task => task.id))
  const openParents = new Set(open.map(task => task.parent_id))
  const candidates = open.filter(task => !openIds.has(task.parent_id ?? '') && !openParents.has(task.id))
  const rows: Task[] = []
  for (let index = 0; index < candidates.length; index += 6) {
    const batch = await Promise.all(candidates.slice(index, index + 6).map(async task =>
      (await taskList('--all', '--parent', task.id)).length === 0 ? task : null,
    ))
    rows.push(...batch.filter(task => task !== null))
  }
  if (rows.length === 0) return null

  const roster: { sessions: { id: string; slug?: string }[] } = JSON.parse(
    await tm('list', '--all', '--ended-since', '7d', '--json'),
  )
  const slugs = new Map(roster.sessions.map(session => [session.id, session.slug]))
  const repo = (task: Task) => task.project ? repositories.get(task.project) ?? task.project : 'Global'
  rows.sort((a, b) => repo(a).localeCompare(repo(b)) || (b.priority ?? 0) - (a.priority ?? 0) ||
    b.created_at - a.created_at || a.id.localeCompare(b.id))

  const lines = [
    '# Daily floating tasks',
    '',
    'Check the tasks to keep and move to their lane; unchecked tasks will be dropped. High priority and recent tasks are marked as suggested.',
    '',
    '<MultiSelect id="keep" prompt="Tasks to keep" size="list">',
  ]

  const snapshot = rows.map((task, index) => {
    const number = index + 1
    const filer = task.extra?.created_by
    const slug = filer ? slugs.get(filer) : undefined
    const filedBy = slug ?? filer
      ?.replace(/^command:tm task create$/, 'cli')
      .replace(/^service:([^@]+)@.*$/, '$1') ?? 'unrecorded'
    const keep = defaultKeep(task, now)
    const lane = suggestedLane(task)
    const reason = keep ? `Suggested to keep. ${rationale(task)}` : rationale(task)
    const attrs = [
      `id="${escapeAttr(task.id)}"`,
      ...(lane ? [`lane="${escapeAttr(lane)}"`] : []),
      `reason="${escapeAttr(reason)}"`,
      `filedBy="${escapeAttr(filedBy)}"`,
    ]
    lines.push(`  <Task ${attrs.join(' ')} />`)
    return {
      number,
      id: task.id,
      project: task.project,
      title: task.title,
      priority: task.priority ?? 0,
      created_at: task.created_at,
      default_keep: keep,
      lane,
    }
  })

  lines.push(
    '</MultiSelect>',
    '',
    '<YesNo id="cancel-note" prompt="Post a cancel note on dropped tasks?" />',
  )
  return { markdown: lines.join('\n') + '\n', snapshot }
}

const scheduled: HookScript = async ({ args, ctx, event }) => {
  const review = await collect(args, event.ts_ms)
  if (!review) return

  const generated = new Date(event.ts_ms).toISOString()
  const name = `floating-tasks-${generated.replace(/[:.]/g, '-')}`
  const directory = join(ctx.stateDir, 'floating-task-reviews')
  await mkdir(directory, { recursive: true, mode: 0o700 })
  const report = join(directory, `${name}.md`)
  await writeFile(report, review.markdown, { mode: 0o600, flag: 'wx' })
  await writeFile(join(directory, `${name}.json`), JSON.stringify({ generated, tasks: review.snapshot }), { mode: 0o600, flag: 'wx' })

  const title = `Floating tasks ${generated.slice(0, 10)} ${generated.slice(11, 16)} UTC`
  await tm('share', report, '--session', 'coordinator', '--no-wait', '--title', title,
    '--question', `${title}. Tap exceptions and send decisions.`,
    '-m', 'High priority and recent tasks start checked to keep. Tap exceptions, then press Send decisions.')
  return { output: `Shared ${review.snapshot.length} floating tasks.` }
}

export default scheduled

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv[2] !== '--dry-run') throw new Error('Use --dry-run to print the list.')
  const review = await collect(process.argv.slice(3), Date.now())
  if (review) process.stdout.write(review.markdown)
}

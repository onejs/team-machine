import { defineRule } from 'team-machine'
// Overridable launch prompt assembly for `tm run` and task-assigned spawns.
// Override globally at ~/.team-machine/config/scripts/session/launch-prompt.ts.

export interface TaskSummary {
  id: string
  title: string
  status: string
  priority?: number | null
  labels: string[]
  body: string
}

export interface LaunchPromptInput {
  mode: 'assignment' | 'intro' | 'both'
  baseIntro: string | null
  task: TaskSummary | null
  spawner: string
  taskSuccession: boolean
  runner?: string | null
  harness?: string | null
  model?: string | null
  verbatimIntro?: boolean
  firstPrompt?: string | null
}

export interface LaunchPromptOutput {
  prompt?: string | null
  assignment?: string | null
  intro?: string | null
  firstPrompt?: string | null
}

const TASK_COMPLETION_INSTRUCTION =
  '[team-machine] For a finite assignment, after recording the task result, run `tm finish -m "<your concise result>"` as a shell command in this session. It records the result and notifies your launcher. A final assistant reply alone does not deliver the result. For a continuing role, follow its waiting and succession instructions instead.'

function priorityLabel(priority: number): string {
  switch (priority) {
    case 0: return 'none'
    case 1: return 'low'
    case 2: return 'med'
    case 3: return 'high'
    case 4: return 'urgent'
    default: return 'unknown'
  }
}

function taskHandoffPrompt(task: TaskSummary, spawner: string): string {
  const lines = [
    `Spawned by ${spawner}: you are assigned Team Machine task ${task.id}: ${task.title}`,
    `Status: ${task.status}`,
  ]
  if (task.priority !== null && task.priority !== undefined) {
    lines.push(`Priority: ${priorityLabel(task.priority)}`)
  }
  if (task.labels.length > 0) {
    lines.push(`Labels: ${task.labels.join(', ')}`)
  }
  let out = lines.join('\n')
  out +=
    `\n\nThis launch claims the task for your session. Link commits and mark the task done when complete. `
    + `Record progress, findings and results as notes on this task (\`tm task update ${task.id} --note\`), never as messages. `
    + `Message your launcher only when you are stopped and cannot do any useful work until it decides; `
    + `a result, a plan or a finished step is not a blocker.`
  const body = task.body.trim()
  if (body.length > 0) {
    out += `\n\nTask body:\n${body}`
  }
  return out
}

function buildAssignment(baseIntro: string | null, task: TaskSummary | null, spawner: string): string | null {
  const base = baseIntro?.trim() || null
  if (!task) return base
  const taskIntro = taskHandoffPrompt(task, spawner)
  return base ? `${taskIntro}\n\n${base}` : taskIntro
}

const SPARK_WAIT_REMINDER =
  '[team-machine] Reminder: to wait on landing, CI, a reply or a child, use one detached `tm wait` or end your turn. Never recheck in a loop.'

function applyLaunchInstructions(input: LaunchPromptInput, prompt: string | null): string | null {
  if (!prompt?.trim() || input.harness !== 'muse' || !input.model?.startsWith('muse-spark') ||
      prompt.includes(SPARK_WAIT_REMINDER)) return prompt
  return `${prompt.trimEnd()}\n\n${SPARK_WAIT_REMINDER}`
}

export function composeLaunchPrompt(input: LaunchPromptInput): LaunchPromptOutput {
  const assignment = buildAssignment(input.baseIntro, input.task, input.spawner)
  const intro = !assignment
    ? null
    : !input.task && !input.taskSuccession
      ? `[team-machine] You were launched by ${input.spawner} to do the work below. `
        + `This is your assignment: start on it now rather than waiting for further confirmation.\n\n${assignment}`
      : `${assignment}\n\n${TASK_COMPLETION_INSTRUCTION}`

  if (input.mode === 'both') {
    return input.verbatimIntro
      ? { assignment, intro, firstPrompt: applyLaunchInstructions(input, input.firstPrompt ?? null) }
      : { assignment, intro: applyLaunchInstructions(input, intro) }
  }
  if (input.mode === 'assignment') {
    return { prompt: assignment }
  }
  return { prompt: applyLaunchInstructions(input, intro) }
}

export default defineRule<'launch-prompt'>((_ctx, request) => composeLaunchPrompt(request as unknown as LaunchPromptInput))

import { createTask, updateTask } from '~/features/tasks/taskActions'
import type { CompactTaskRow, TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { openTasksForSession, queueOrderWrites, queueWithTaskAt } from '~/features/tasks/taskView'

export function moveQueuedTask(tasks: readonly CompactTaskRow[], sessionId: string, id: string, edge: 'first' | 'last') {
  const queue = openTasksForSession(tasks, sessionId)
  for (const write of queueOrderWrites(queue, queueWithTaskAt(queue, id, edge))) updateTask(write)
}

// a task typed into a chat joins the back of that agent's open queue; its first
// line is the title and the rest the body.
export function addQueuedTask({ tasks, sessionId, project, text }: {
  tasks: readonly TaskAssignmentRow[]
  sessionId: string
  project?: string
  text: string
}): string {
  const queue = openTasksForSession(tasks, sessionId)
  for (const write of queueOrderWrites(queue, queue.map((task) => task.id))) updateTask(write)
  const [first = '', ...rest] = text.trim().split('\n')
  const title = first.trim()
  createTask({
    title,
    body: rest.join('\n').trim() || undefined,
    assignees: [sessionId],
    project,
    queue_order: queue.length,
  })
  return title
}

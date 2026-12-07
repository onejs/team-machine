import type { ProjectRow, TaskRow } from '~/features/tm/zeroSchema'
import type { MobileOverviewCardItem } from './mobileOverviewTypes'
import { priorityLabel, statusColor, statusLabel } from '~/features/tasks/taskView'
import { repoThemeName } from '../repoTheme'

export function buildTaskOverviewCards(
  tasks: readonly TaskRow[],
  projects: readonly ProjectRow[],
  showCompleted: boolean
): MobileOverviewCardItem[] {
  const projectById = new Map(projects.map((project) => [project.project_id, project]))
  return tasks
    .filter((task) => showCompleted || (task.status !== 'done' && task.status !== 'canceled'))
    .slice()
    .sort(
      (a, b) =>
        taskStatusRank(a.status) - taskStatusRank(b.status) ||
        Number(b.priority ?? 0) - Number(a.priority ?? 0) ||
        Number(b.updated_at || 0) - Number(a.updated_at || 0) ||
        a.title.localeCompare(b.title)
    )
    .map((task) => {
      const project = task.project ? projectById.get(task.project) : undefined
      const projectName = project?.name
      const priority = priorityLabel(task.priority)
      const owner = task.claimed_by || task.assignees?.[0]
      const detail = owner ? `@${owner}` : priority && priority !== 'none' ? `${priority} priority` : undefined
      const summary = task.active_form?.trim() || firstContentLine(task.body)
      return {
        type: 'card',
        id: task.id,
        title: task.title,
        subtitle: projectName || 'No project',
        summary,
        detail,
        badge: statusLabel(task.status),
        glyph: 'task',
        statusColor: statusColor(task.status),
        accentTheme: project ? repoThemeName(project.color_slot) : undefined,
        accessibilityLabel: `Open ${task.title}, ${statusLabel(task.status)}${projectName ? `, ${projectName}` : ''}`,
      }
    })
}

function taskStatusRank(status: string) {
  if (status === 'blocked') return 0
  if (status === 'in_progress') return 1
  if (status === 'open') return 2
  if (status === 'done') return 3
  if (status === 'canceled') return 4
  return 5
}

function firstContentLine(body: string | null | undefined) {
  return body?.split('\n').map((line) => line.trim()).find(Boolean)
}

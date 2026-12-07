import { mutations, serverWhere, type MutatorContext } from 'limesync/data'
import type { ReadonlyJSONObject, ReadonlyJSONValue } from 'limesync/zero'
import type { CloudTaskDelivery } from '../../cloud/controlProtocol'
import { zql } from '../queryBuilder'

const writePermission = serverWhere('task', () => true)

type TaskEdit = {
  delivery?: CloudTaskDelivery
  id: string
  title?: string
  status?: string
  body?: string
  priority?: number
  assignees?: string[]
  unassign?: string[]
  labels?: string[]
  remove_labels?: string[]
  blocked_by?: string[]
  remove_blockers?: string[]
  claim?: string
  release?: boolean
  parent_id?: string
  placement?: string
  queue_order?: number
}

function patchList(current: readonly string[] | null | undefined, add?: string[], remove?: string[]) {
  return [...new Set([...(current ?? []), ...(add ?? [])])].filter((value) => !remove?.includes(value))
}

async function editTask({ tx }: MutatorContext, input: TaskEdit, link?: { session?: string; commit?: string }) {
  const { id, title, status, priority, parent_id, body, placement } = input
  const full = await tx.run(zql.task.where('id', id).one())
  const list = await tx.run(zql.task_assignment.where('id', id).one())
  const row = full ?? list
  if (!row) return
  const shared = {
    id,
    ...(title === undefined ? {} : { title: title.trim() }),
    ...(status === undefined ? {} : { status }),
    ...(priority === undefined ? {} : { priority }),
    ...(parent_id === undefined ? {} : { parent_id: parent_id || null }),
    ...(input.release ? { claimed_by: null } : input.claim ? { claimed_by: input.claim } : {}),
    ...(input.assignees || input.unassign ? { assignees: patchList(row.assignees, input.assignees, input.unassign) } : {}),
    ...(input.labels || input.remove_labels ? { labels: patchList(row.labels, input.labels, input.remove_labels) } : {}),
    ...(input.blocked_by || input.remove_blockers ? { blocked_by: patchList(row.blocked_by, input.blocked_by, input.remove_blockers) } : {}),
    ...(link?.session ? { sessions: patchList(row.sessions, [link.session]) } : {}),
  }
  if (list) await tx.mutate.task_assignment.update(shared)
  if (full) await tx.mutate.task.update({
    ...shared,
    ...(body === undefined ? {} : { body }),
    ...(placement === undefined ? {} : { placement }),
    ...(link?.commit ? { commits: patchList(full.commits, [link.commit]) } : {}),
  })
}

export const mutate = mutations('task', writePermission, {
  create: async (
    { tx },
    input: {
      delivery?: CloudTaskDelivery
      request_id?: string
      created_at?: number
      title: string
      body?: string
      status?: string
      assignees?: string[]
      labels?: string[]
      priority?: number
      cwd?: string
      project?: string
      parent_id?: string
      queue_order?: number
    },
  ) => {
    if (!input.request_id) return
    const parent = input.parent_id && await tx.run(zql.task_assignment.where('id', input.parent_id).one())
    const project = input.project && await tx.run(zql.project.where('project_id', input.project).one())
    const row = {
      id: input.request_id, title: input.title.trim(), status: input.status ?? 'open',
      machine_id: input.delivery?.machineID ?? ((parent && parent.machine_id) || (project && project.machine_id) || null),
      project: input.project ?? (parent && parent.project) ?? null, parent_id: input.parent_id ?? null,
      priority: input.priority ?? null, assignees: input.assignees ?? [], labels: input.labels ?? [],
      sessions: [], created_at: input.created_at ?? 0, updated_at: input.created_at ?? 0,
    }
    await tx.mutate.task_assignment.upsert(row)
    await tx.mutate.task.upsert({ ...row, body: input.body ?? '', backend: 'file', commits: [], links: [], extra: {} })
  },
  update: async (ctx, input: TaskEdit) => editTask(ctx, input),
  setStatus: async (ctx, input: { id: string; status: string; delivery?: CloudTaskDelivery }) => editTask(ctx, input),
  assign: async (ctx, input: { id: string; assignee: string; delivery?: CloudTaskDelivery }) => editTask(ctx, { id: input.id, assignees: [input.assignee] }),
  link: async (ctx, input: { id: string; session?: string; commit?: string; delivery?: CloudTaskDelivery }) => editTask(ctx, { id: input.id }, input),
  setSlots: async (
    { tx },
    input: {
      delivery?: CloudTaskDelivery
      id: string
      limit: number
      group?: string
      effort?: string
      permissions?: string
      execution_target?: string
      placement?: string
      workflow?: string
      max?: number
    }
  ) => {
    const full = await tx.run(zql.task.where('id', input.id).one())
    const list = await tx.run(zql.task_assignment.where('id', input.id).one())
    const patchExtra = (raw: unknown): ReadonlyJSONObject => {
      const base = raw && typeof raw === 'object' && !Array.isArray(raw) ? (raw as ReadonlyJSONObject) : {}
      const prevSlots = base.slots && typeof base.slots === 'object' && !Array.isArray(base.slots)
        ? (base.slots as ReadonlyJSONObject)
        : {}
      const nextSlots: Record<string, ReadonlyJSONValue> = {
        ...prevSlots,
        limit: input.limit,
        updated_at: Date.now(),
      }
      delete nextSlots.removed
      const setOpt = (key: string, value: string | undefined) => {
        if (value === undefined) return
        if (value === '') delete nextSlots[key]
        else nextSlots[key] = value
      }
      setOpt('group', input.group)
      setOpt('effort', input.effort)
      setOpt('permissions', input.permissions)
      setOpt('execution_target', input.execution_target)
      setOpt('placement', input.placement)
      setOpt('workflow', input.workflow)
      if (input.max !== undefined) nextSlots.max = input.max
      return { ...base, slots: nextSlots }
    }
    if (list) await tx.mutate.task_assignment.update({ id: input.id, extra: patchExtra(list.extra) })
    if (full) await tx.mutate.task.update({ id: input.id, extra: patchExtra(full.extra) })
  },
})

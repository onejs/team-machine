import { cloudConnectionMode } from '../tm/cloud/cloudConnectionState'
import type { CloudTaskDelivery } from '../tm/cloud/controlProtocol'
import type { MutatorResult } from 'limesync/zero'
import { randomID } from '../tm/encryption/random'
import { showToast } from '../../interface/platform/toast'
import { observeMutation, waitForZeroReady, zero } from '../tm/zeroClient'

export const TIME_SENSITIVE_LABEL = 'time-sensitive'

async function submitTask<T extends { id?: string; parent_id?: string; project?: string }>(
  name: string, input: T, write: (input: T & { delivery?: CloudTaskDelivery }) => MutatorResult,
): Promise<boolean> {
  try {
    await waitForZeroReady()
    const delivery = cloudConnectionMode() === 'daemon' ? undefined
      : await (await import('../tm/cloud/taskWrite')).prepareTaskDelivery(name, input)
    const mutation = write(delivery ? { ...input, delivery } : input)
    void observeMutation(mutation)
    const accepted = await mutation.client
    if (accepted.type === 'success') return true
    showToast(accepted.error.message || 'Could not save the task on this device.')
    return false
  } catch (error) {
    showToast(error instanceof Error ? error.message : 'Could not save the task on this device.')
    return false
  }
}

export function createTask(input: Omit<Parameters<typeof zero.mutate.task.create>[0], 'request_id' | 'created_at' | 'delivery'>) {
  return submitTask('create', { ...input, request_id: `t-${randomID()}`, created_at: Date.now() }, (args) => zero.mutate.task.create(args))
}

export function updateTask(input: Omit<Parameters<typeof zero.mutate.task.update>[0], 'delivery'>) {
  return submitTask('update', input, (args) => zero.mutate.task.update(args))
}

export function timeSensitiveChange(enabled: boolean) {
  return enabled ? { labels: [TIME_SENSITIVE_LABEL] } : { remove_labels: [TIME_SENSITIVE_LABEL] }
}

export function setTaskStatus(id: string, status: string) {
  return submitTask('setStatus', { id, status }, (args) => zero.mutate.task.setStatus(args))
}

export function assignTask(id: string, assignee: string) {
  return submitTask('assign', { id, assignee }, (args) => zero.mutate.task.assign(args))
}

export function linkTask(input: Omit<Parameters<typeof zero.mutate.task.link>[0], 'delivery'>) {
  return submitTask('link', input, (args) => zero.mutate.task.link(args))
}

export function setTaskSlots(input: Omit<Parameters<typeof zero.mutate.task.setSlots>[0], 'delivery'>) {
  return submitTask('setSlots', input, (args) => zero.mutate.task.setSlots(args))
}

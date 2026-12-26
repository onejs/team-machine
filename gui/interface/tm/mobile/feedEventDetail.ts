import { useSyncExternalStore } from 'react'
import type { ChangedFile, DiffLine } from '~/features/tm/types'
import type { Read } from '../codeState'
import { hasFileDiff } from '../diffPatch'

export type FeedEventDetailKind = 'command' | 'file' | 'message' | 'task' | 'helper'

// one detail sheet per feed: rows publish what was tapped here instead of each
// mounting a sheet or threading a callback through every row.
export type FeedEventDetail = {
  kind: FeedEventDetailKind
  title: string
  command: string
  // rich body text for fleet messages.
  body?: string
  status?: string
  statusDetail?: string
  recipient?: string
  recipientSessionId?: string
  model?: string
  sessionId?: string
  // names the call whose printed output the sheet reads
  callId?: string
  filePath?: string
  fileReadOnly?: boolean
  fileDiff?: DiffLine[]
  // set when the tapped row references a durable task: the sheet renders our
  // existing TaskDetailView instead of a raw CLI command dump.
  taskId?: string
}

export function feedEventDetailTitle(detail: FeedEventDetail | null): string {
  if (!detail) return ''
  return detail.filePath?.split('/').filter(Boolean).at(-1) ?? detail.title
}

export function feedEventDetailCopyText(detail: FeedEventDetail, file?: ChangedFile, source?: Read<string>, output?: string): string {
  if (file && hasFileDiff(file)) return file.patch ?? copyDiffLines(file.diff)
  if (source?.status === 'ready') return source.value
  if (detail.fileDiff?.length) return copyDiffLines(detail.fileDiff)
  if (detail.taskId && detail.kind === 'task') return detail.taskId
  if (detail.kind === 'message' && detail.body) return detail.body
  return [detail.command, output].filter(Boolean).join('\n\n')
}

// a helper was given a task and answered it; anything else ran a command that printed
export function feedEventDetailSections(detail: FeedEventDetail) {
  return detail.kind === 'helper' ? { command: 'Task', output: 'Answer' } : { command: 'Command', output: 'Output' }
}

function copyDiffLines(lines: DiffLine[]): string {
  return lines.map(({ kind, text }) => {
    const prefix = kind === 'add' ? '+' : kind === 'del' ? '-' : kind === 'ctx' ? ' ' : ''
    return `${prefix}${text}`
  }).join('\n')
}

let current: FeedEventDetail | null = null
const listeners = new Set<() => void>()

export function openFeedEventDetail(detail: FeedEventDetail) {
  current = detail
  for (const listener of listeners) listener()
}

export function closeFeedEventDetail() {
  if (!current) return
  current = null
  for (const listener of listeners) listener()
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function useFeedEventDetail() {
  return useSyncExternalStore(subscribe, () => current)
}

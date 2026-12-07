import facets from './tool-facets.json'
import { condenseToolArgs } from '~/features/session/timelineModel'
import type { ActivityGroupSummaryCounts, ActivityItemKind } from './types'

const ACTIVITY_GROUP_EDGE_ITEMS = 3

export function boundedActivityGroupPreview<T>(items: T[]): T[] {
  if (items.length <= ACTIVITY_GROUP_EDGE_ITEMS * 2) return items
  return [
    ...items.slice(0, ACTIVITY_GROUP_EDGE_ITEMS),
    ...items.slice(-ACTIVITY_GROUP_EDGE_ITEMS),
  ]
}

export type ToolFacet = 'run' | 'edit' | 'read' | 'search' | 'fetch' | 'todo' | 'task' | 'wait' | 'notice' | 'other'

export type ToolChip = {
  facet: ToolFacet
  // original tool title (`bash`, `run_command`, `z`), used for the collapsed count
  name: string
  label: string
  detail: string
  failed: boolean
  status: string
  output?: string
}

const toolFacets = new Map<string, keyof typeof facets>()
for (const facet of Object.keys(facets) as (keyof typeof facets)[]) {
  for (const name of facets[facet]) toolFacets.set(name, facet)
}
const toolLabels: Record<string, string> = {
  killshell: 'Kill', bashoutput: 'Output', applypatch: 'Patch',
  write: 'Write', writefile: 'Write', glob: 'Glob', agent: 'Agent',
}

export function toolChip(item: {
  kind: ActivityItemKind | 'activity'
  title: string
  body?: string
  status?: string
  statusDetail?: string
  output?: string
}): ToolChip {
  const title = (item.title ?? '').trim()
  const body = item.kind === 'tool' ? condenseToolArgs(item.body) : (item.body ?? '').trim()
  const rawStatus = (item.status ?? '').trim()
  const rawOutput = item.output?.trim() || item.statusDetail?.trim() || undefined
  const failed = /^(error|failed)$/i.test(rawStatus) || /^(error|failed)$/i.test(item.statusDetail ?? '')
  const status = rawStatus || (failed ? 'failed' : rawOutput ? 'done' : 'running')
  const output = rawOutput && rawOutput.length > 800 ? `${rawOutput.slice(0, 799).trimEnd()}…` : rawOutput
  if (item.kind === 'file') {
    return { facet: 'edit', name: title || 'file', label: 'File', detail: body || title, failed, status, output }
  }
  const name = title.toLowerCase().replace(/[\s_-]/g, '')
  const facet = toolFacets.get(name)
  if (facet) return { facet, name: title, label: toolLabels[name] ?? facet[0].toUpperCase() + facet.slice(1), detail: body, failed, status, output }
  if (!item.body?.trim() && /\s/.test(title)) {
    const first = title.split(/\s+/)[0] || 'run'
    return { facet: 'run', name: first, label: 'Run', detail: title, failed, status, output }
  }
  return { facet: 'other', name: title || 'tool', label: '', detail: body ? `${title} ${body}` : title, failed, status, output }
}

export function activityGroupSummaryCounts(chips: ToolChip[]): ActivityGroupSummaryCounts {
  const counts: ActivityGroupSummaryCounts = {
    run: 0,
    edit: 0,
    read: 0,
    search: 0,
    fetch: 0,
    todo: 0,
    other: 0,
    failed: 0,
  }
  for (const chip of chips) {
    if (chip.failed) counts.failed++
    if (chip.facet === 'task') counts.other++
    else if (chip.facet === 'wait') counts.wait = (counts.wait ?? 0) + 1
    else if (chip.facet === 'notice') counts.notice = (counts.notice ?? 0) + 1
    else counts[chip.facet]++
  }
  return counts
}

export function combineActivityGroupSummaryCounts(
  summaries: readonly ActivityGroupSummaryCounts[]
): ActivityGroupSummaryCounts {
  const combined: ActivityGroupSummaryCounts = {
    run: 0,
    edit: 0,
    read: 0,
    search: 0,
    fetch: 0,
    todo: 0,
    other: 0,
    failed: 0,
  }
  for (const summary of summaries) {
    combined.run += summary.run
    combined.edit += summary.edit
    combined.read += summary.read
    combined.search += summary.search
    combined.fetch += summary.fetch
    combined.todo += summary.todo
    combined.other += summary.other
    if (summary.wait) combined.wait = (combined.wait ?? 0) + summary.wait
    if (summary.notice) combined.notice = (combined.notice ?? 0) + summary.notice
    combined.failed += summary.failed
  }
  return combined
}

// "Ran 4 commands, edited 2 files" for the chat timeline: the two largest
// facets, in reading order, with the rest folded into the count.
export function activityGroupLabels(counts: ActivityGroupSummaryCounts, running = false) {
  const n = (count: number, one: string, many: string) => (count === 1 ? one : many.replace('#', String(count)))
  const parts: [number, string][] = [
    [counts.run, n(counts.run, running ? 'Running a command' : 'Ran a command', running ? 'Running # commands' : 'Ran # commands')],
    [counts.edit, n(counts.edit, running ? 'Editing a file' : 'Edited a file', running ? 'Editing # files' : 'Edited # files')],
    [counts.read, n(counts.read, running ? 'Reading a file' : 'Read a file', running ? 'Reading # files' : 'Read # files')],
    [counts.search, running ? 'Searching' : n(counts.search, 'Searched once', 'Searched # times')],
    [counts.fetch, n(counts.fetch, running ? 'Fetching a page' : 'Fetched a page', running ? 'Fetching # pages' : 'Fetched # pages')],
    [counts.todo, running ? 'Updating todos' : 'Updated todos'],
    [counts.other, n(counts.other, running ? 'Using a tool' : 'Used a tool', running ? 'Using # tools' : 'Used # tools')],
    [counts.wait ?? 0, running ? 'Waiting' : n(counts.wait ?? 0, 'Waited once', 'Waited # times')],
    [counts.notice ?? 0, n(counts.notice ?? 0, 'Got a notice', 'Got # notices')],
  ]
  const shown = parts.filter(([n]) => n > 0).sort((a, b) => b[0] - a[0]).slice(0, 2)
  const summary = shown.map(([, label], index) => (index ? label.charAt(0).toLowerCase() + label.slice(1) : label)).join(', ')
  return { summary: summary || 'No tools', failure: counts.failed ? `${counts.failed} failed` : undefined }
}

// Small text-formatting helpers shared across the control-room views.

import { nowMs } from '~/features/tm/now'

const MS_MIN = 60_000
const MS_HOUR = 3_600_000
const MS_DAY = 86_400_000
const localClockLabels: (string | undefined)[] = new Array(1440)
const localHourLabels = [
  '12 AM', '1 AM', '2 AM', '3 AM', '4 AM', '5 AM',
  '6 AM', '7 AM', '8 AM', '9 AM', '10 AM', '11 AM',
  '12 PM', '1 PM', '2 PM', '3 PM', '4 PM', '5 PM',
  '6 PM', '7 PM', '8 PM', '9 PM', '10 PM', '11 PM',
] as const

/** truncate the middle of a string to fit `max` chars, keeping head + tail. */
// running text from separate phrases: each unpunctuated phrase but the last ends with a period
export function joinPhrases(parts: readonly string[]) {
  return parts.map((part, index) => (index < parts.length - 1 && !/[.!?:;,…]$/u.test(part) ? `${part}.` : part)).join(' ')
}

export function middleEllipsis(value: string, max: number) {
  if (value.length <= max) return value
  const left = Math.ceil((max - 1) * 0.58)
  const right = Math.max(4, max - 1 - left)
  return `${value.slice(0, left)}…${value.slice(-right)}`
}

/** short hour label ("12 AM", "3 PM") without triggering JSC ICU initialization. */
export function hourLabel(ms?: number) {
  if (!ms) return ''
  const date = new Date(ms)
  if (Number.isNaN(date.getTime())) return ''
  return localHourLabels[date.getHours()] ?? ''
}

/** HH:MM clock label for a timestamp; '' for a missing/zero time. */
export function clockTime(ms?: number) {
  if (!ms) return ''
  const date = new Date(ms)
  if (Number.isNaN(date.getTime())) return ''
  const hours = date.getHours()
  const minutes = date.getMinutes()
  const slot = hours * 60 + minutes
  let formatted = localClockLabels[slot]
  if (formatted === undefined) {
    const h12 = hours % 12 || 12
    const mm = minutes < 10 ? `0${minutes}` : String(minutes)
    formatted = `${h12}:${mm} ${hours < 12 ? 'AM' : 'PM'}`
    localClockLabels[slot] = formatted
  }
  return formatted
}
// hardcoded month and weekday names (not toLocale*) so formatting avoids cold
// ICU locale loads on native startup and stays identical across web and native.
export const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const
export const SHORT_WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'] as const
const WEEKDAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday']

function startOfLocalDay(ms: number) {
  const date = new Date(ms)
  date.setHours(0, 0, 0, 0)
  return date.getTime()
}

/** calendar key for grouping a feed by local day. */
export function dayKey(ms: number) {
  const date = new Date(ms)
  return `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`
}

/**
 * sticky feed heading: "Today", "Yesterday", a weekday within the last week,
 * then an absolute date. hardcoded names keep the native runtimes aligned with web.
 */
export function dayHeading(ms?: number, now: number = nowMs()) {
  if (!ms) return ''
  const days = Math.round((startOfLocalDay(now) - startOfLocalDay(ms)) / MS_DAY)
  if (days === 0) return 'Today'
  if (days === 1) return 'Yesterday'
  if (days > 1 && days < 7) return WEEKDAYS[new Date(ms).getDay()]
  const date = new Date(ms)
  const base = `${MONTHS[date.getMonth()]} ${date.getDate()}`
  return new Date(now).getFullYear() === date.getFullYear() ? base : `${base}, ${date.getFullYear()}`
}

/**
 * Compact relative label for tight rails/rows: "now", "5m", "2h", "3d", "2w",
 * "3mo" — single unit, no "ago" suffix. The one canonical implementation for
 * the app's compact timestamps.
 */
export function relativeTime(ms?: number, now: number = nowMs()) {
  if (!ms) return ''
  const delta = now - ms
  if (delta < 45_000) return 'now'
  const minutes = Math.floor(delta / MS_MIN)
  if (minutes < 60) return `${Math.max(1, minutes)}m`
  const hours = Math.floor(delta / MS_HOUR)
  if (hours < 24) return `${hours}h`
  const days = Math.floor(delta / MS_DAY)
  if (days < 7) return `${days}d`
  const weeks = Math.floor(days / 7)
  if (weeks < 5) return `${weeks}w`
  return `${Math.floor(days / 30)}mo`
}

/**
 * Readable "time ago" for feed cards and roomy surfaces: "just now", "5m ago",
 * "2h ago", "yesterday", "4d ago", then an absolute date ("Jun 3", or
 * "Jun 3, 2024" across years) once it's older than a week.
 */
export function timeAgo(ms?: number, now: number = nowMs()) {
  if (!ms) return ''
  const delta = now - ms
  if (delta < MS_MIN) return 'just now'
  const minutes = Math.floor(delta / MS_MIN)
  if (minutes < 60) return `${minutes}m ago`
  const hours = Math.floor(delta / MS_HOUR)
  if (hours < 24) return `${hours}h ago`
  const days = Math.floor(delta / MS_DAY)
  if (days === 1) return 'yesterday'
  if (days < 7) return `${days}d ago`
  const date = new Date(ms)
  const base = `${MONTHS[date.getMonth()]} ${date.getDate()}`
  return new Date(now).getFullYear() === date.getFullYear() ? base : `${base}, ${date.getFullYear()}`
}

/** parse a comma-separated file-path list into trimmed, non-empty paths. */
export function filePaths(body?: string) {
  if (!body) return []
  return body
    .split(',')
    .map((part) => part.trim())
    .filter(Boolean)
}

// playback clocks count complete seconds, including after an hour.
export function playbackTime(seconds: number): string {
  const total = Math.floor(Math.max(0, seconds))
  const minutes = Math.floor(total / 60)
  const tail = String(total % 60).padStart(2, '0')
  return minutes < 60
    ? `${minutes}:${tail}`
    : `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, '0')}:${tail}`
}

type MarkupTag = { name: string; attrs: Record<string, string> }

const BLOCK_START_RE = /(^|\n)( {0,3})<([A-Z][\w]*)(?=[\s/>]|$)/g
const TAG_RE = /<(\/?)([A-Z][\w]*)((?:\s+[\w-]+(?:=(?:"[^"]*"|'[^']*'|\{[^}]*\}))?)*)\s*(\/?)>/y
const ATTR_RE = /([\w-]+)(?:=(?:"([^"]*)"|'([^']*)'|\{([^}]*)\}))?/g
const FENCE_LINE_RE = /^ {0,3}(`{3,}|~{3,})/

function tagAttrs(source: string): Record<string, string> {
  const attrs: Record<string, string> = {}
  for (const match of source.matchAll(ATTR_RE)) {
    attrs[match[1]!] = (match[2] ?? match[3] ?? match[4]?.replace(/^\s*["']|["']\s*$/g, '') ?? 'true').trim()
  }
  return attrs
}

function tagLabel({ attrs }: MarkupTag): string | undefined {
  return attrs.title || attrs.prompt || attrs.label || attrs.alt || attrs.id || undefined
}

function blockSummary(root: MarkupTag, children: readonly MarkupTag[]): string {
  const options = children.filter((tag) => tag.name === 'Option').length
  const parts = (() => {
    switch (root.name) {
      case 'SingleChoice':
      case 'MultiSelect':
      case 'MultiSelectGrid':
        return [root.attrs.prompt, options ? `${options} ${options === 1 ? 'choice' : 'choices'}` : undefined]
      case 'YesNo':
        return [root.attrs.prompt, `${root.attrs.yesLabel || 'Yes'} or ${root.attrs.noLabel || 'No'}`]
      case 'Metric':
        return [[root.attrs.label, root.attrs.value].filter(Boolean).join(' ')]
      case 'MetricGrid':
        return children.filter((tag) => tag.name === 'Metric').slice(0, 3)
          .map((tag) => [tag.attrs.label, tag.attrs.value].filter(Boolean).join(' '))
      default:
        return [tagLabel(root) ?? children.slice(0, 3).map(tagLabel).filter(Boolean).join(', ')]
    }
  })()
  return joinPhrases(parts.filter((part): part is string => Boolean(part)))
}

// a feed card is a preview: each interactive block (picker, metric grid, chart)
// becomes one plain line, and the opened card renders the working block.
export function summarizeMarkupBlocks(markdown: string): string {
  if (!markdown.includes('<')) return markdown
  const fenced: boolean[] = []
  let inFence = false
  for (const line of markdown.split('\n')) {
    const fence = FENCE_LINE_RE.test(line)
    fenced.push(inFence || fence)
    if (fence) inFence = !inFence
  }
  const lineAt = (index: number) => markdown.slice(0, index).split('\n').length - 1
  let out = ''
  let cursor = 0
  for (const start of markdown.matchAll(BLOCK_START_RE)) {
    const at = start.index! + start[1]!.length + start[2]!.length
    if (at < cursor || fenced[lineAt(at)]) continue
    const children: MarkupTag[] = []
    let root: MarkupTag | undefined
    let depth = 0
    let end = markdown.length
    let index = at
    while (index < markdown.length) {
      const next = markdown.indexOf('<', index)
      if (next < 0) break
      TAG_RE.lastIndex = next
      const tag = TAG_RE.exec(markdown)
      if (!tag) {
        index = next + 1
        continue
      }
      const [, closing, name, attrSource, selfClosing] = tag
      index = TAG_RE.lastIndex
      if (closing) depth -= 1
      else {
        const parsed = { name: name!, attrs: tagAttrs(attrSource ?? '') }
        if (root) children.push(parsed)
        else root = parsed
        if (!selfClosing) depth += 1
      }
      if (depth <= 0) {
        end = index
        break
      }
    }
    if (!root) continue
    out += markdown.slice(cursor, at) + blockSummary(root, children)
    cursor = end
  }
  return out + markdown.slice(cursor)
}

export function feedPreviewText(body: string): string {
  return summarizeMarkupBlocks(body)
    .replace(/!?\[((?:\\.|[^\]])*)\]\(tm-share:\/\/[^)]+\)/g, '$1')
    .replace(/[*_`#>]/g, '')
    .replace(/\s+/g, ' ')
    .trim()
}

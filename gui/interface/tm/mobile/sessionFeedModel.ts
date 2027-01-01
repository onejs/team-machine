import { nowMs } from '~/features/tm/now'
import { IS_MACOS, IS_MOBILE, IS_WEB } from '~/features/tm/platform'
import type { ActivityGroupSummaryCounts, ActivityItem, DiffLine, PlanStep } from '~/features/tm/types'
import {
  activityGroupLabels,
  activityGroupSummaryCounts,
  combineActivityGroupSummaryCounts,
  toolChip,
} from '~/features/tm/activityGroup'
import { hideKeyPaths } from '../composerModel'
import { attachmentGroupItems, buildAttachmentFeedGroups, isUserAttachmentGroup, type AttachmentGroup } from '../sessionAttachments'
import { isImagePath } from '../shareMedia'
import { normalizeConversation, type ConversationQuestionState } from '../conversationNormalization'
import { joinPhrases } from '../textUtils'

// user + assistant messages render VERBATIM — we never truncate the user's own
// words or the agent's prose reply. they must stay fully readable AND copyable
// (a prior 800-char cap silently cut off long sends, and the clipped text was
// all you could copy back out). only oversized tool/event bodies are capped,
// since those can be pathologically large machine output, not prose.
const MOBILE_CHAT_EVENT_BODY_MAX = 2000
const TRUNCATED_TEXT_SUFFIX = '...'
const MIN_VISIBLE_TIMESTAMP_MS = Date.UTC(2000, 0, 1)

export type ChatEventKind = 'activity' | 'tool' | 'file' | 'state' | 'control' | 'notice' | 'note'

export type ChatEventItem = {
  id: string
  callId?: string
  kind: ChatEventKind
  title: string
  body?: string
  // what the agent says this call does
  description?: string
  status?: string
  statusDetail?: string
  tsMs?: number
  seq?: number
}

export type ChatRow = ChatRowBody & {
  // the day-turn label printed above this row. it rides on the row it labels
  // instead of being a sibling row, because the first loaded row always owns a
  // label and a backfill that prepends same-day rows deletes it. a deleted
  // sibling is the scroll anchor the native list was holding.
  daySeparator?: number
  // the finished turn whose work row folds this one away until it is opened
  workId?: string
}

export type ShareReplyRef = {
  label: string
  shareId?: string
}

type ChatRowBody =
  | { type: 'assistant'; id: string; tsMs: number; seq?: number; text: string }
  // what the agent says about its work between steps, quieter than a reply
  | { type: 'note'; id: string; tsMs: number; seq?: number; text: string }
  | { type: 'user'; id: string; tsMs: number; seq?: number; text: string; rawText?: string; sender?: ActivityItem['sender']; question?: string; replyTo?: ShareReplyRef; status?: string; statusDetail?: string; task?: LaunchTask }
  | {
      type: 'question'
      id: string
      tsMs: number
      seq?: number
      item: ActivityItem
      answerable: boolean
      answerStatus?: string
    }
  | {
      type: 'eventGroup'
      id: string
      kind: ChatEventKind
      toolStartSeq?: number
      tsMs: number
      seq?: number
      items: ChatEventItem[]
      // every call the client holds for this burst, oldest first. `items` is
      // the tail shown by default; the rest wait behind the earlier count.
      allItems: ChatEventItem[]
      latest: ChatEventItem
      totalCount: number
      hiddenCount: number
      summaryCounts: ActivityGroupSummaryCounts
      summary: string
      failure?: string
      anyError: boolean
      anyRunning: boolean
      // every id this group's disclosure answers to. a live tail run is keyed by
      // its first event; once prose closes it, the following row becomes its key.
      disclosureIds?: string[]
    }
  | { type: 'attachment'; id: string; tsMs: number; seq?: number; group: AttachmentGroup }
  // consecutive fleet commands (tm send, tm run, tm share...) as one row of chips
  | { type: 'fleet'; id: string; tsMs: number; seq?: number; chips: FleetChip[] }
  // a session-level event printed in the timeline as a centered line, like the session ending
  // or the agent's check of its goal, whose detail says why it is or isn't met
  | { type: 'notice'; sharing?: boolean; goal?: 'met' | 'open'; id: string; tsMs: number; seq?: number; text: string; detail?: string }
  // a finished turn's calls and the sentences between them, folded to one line
  | { type: 'work'; id: string; tsMs: number; seq?: number; label: string; summary: string }
  // the agent's to-do list for this turn, kept current by its later updates
  | { type: 'plan'; id: string; tsMs: number; seq?: number; steps: PlanStep[] }
  // a respawn's seam in the agent's one chat: the run above handed off to the run below
  | { type: 'handoff'; id: string; tsMs: number; seq?: number; from: HandoffParty; to: HandoffParty }

export type HandoffParty = { label?: string; harness?: string }

export function rowAnimatesOwnHeight(row: ChatRow, hardwareSkin: boolean): boolean {
  return IS_MOBILE && !hardwareSkin && row.type === 'user'
}

export type FleetCommandVerb =
  | 'send'
  | 'run'
  | 'share'
  | 'handoff'
  | 'respawn'
  | 'stop'
  | 'finish'
  | 'ask'
  | 'alert'
  | 'update'
  | 'task'
  | 'wait'
  | 'git'
  | 'helper'

export type ActiveToolItem = {
  id: string
  callId?: string
  label: string
  command: string
  status?: string
  statusDetail?: string
  filePath?: string
}

const EMPTY_ACTIVE_TOOLS: readonly ActiveToolItem[] = Object.freeze([])

// unified auto-disclosure predicate shared by tool bursts and fleet rows:
// live rows arriving while watching a chat open consistently whether the
// agent ran a tool or sent a fleet message.
export function isRowAutoDisclosed(row: ChatRow): boolean {
  if (row.type === 'eventGroup') {
    return row.items.some((item) => item.kind === 'tool' || item.kind === 'file')
  }
  if (row.type === 'fleet') {
    return row.chips.some((chip) => Boolean(chip.message))
  }
  return false
}

// reads currently in-flight tool calls from the trailing running row only
// while the session is actively working, so an interrupted/killed turn's stale
// running item never lingers and the scan stays O(1) at the tail.
export function extractActiveTools(rows: readonly ChatRow[], working: boolean): readonly ActiveToolItem[] {
  if (!working || rows.length === 0) return EMPTY_ACTIVE_TOOLS
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i]!
    if (row.type === 'user' || row.type === 'assistant' || row.type === 'note' || row.type === 'notice' || row.type === 'work') break
    if (row.type === 'eventGroup') {
      if (!row.anyRunning) break
      const active: ActiveToolItem[] = []
      for (let j = row.items.length - 1; j >= 0; j--) {
        const item = row.items[j]!
        if (!isRunningStatus(item.status)) continue
        const command = formatCommandText(item) ?? editExcerpt(item) ?? [item.title, item.body].filter(Boolean).join(' ')
        active.push({
          id: item.id,
          callId: item.callId,
          label: eventLineText(item),
          command,
          status: item.status,
          statusDetail: item.statusDetail,
          filePath: eventItemFilePaths(item)[0],
        })
      }
      return active.length ? active : EMPTY_ACTIVE_TOOLS
    }
    if (row.type === 'fleet') {
      const runningChips = row.chips.filter((chip) => chip.running)
      if (!runningChips.length) break
      return runningChips.reverse().map((chip) => ({
        id: chip.id,
        label: chip.label,
        command: chip.command,
        status: chip.item.status,
        statusDetail: chip.item.statusDetail,
      }))
    }
  }
  return EMPTY_ACTIVE_TOOLS
}

export function sameActiveTools(a: readonly ActiveToolItem[], b: readonly ActiveToolItem[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    const left = a[i]!
    const right = b[i]!
    if (
      left.id !== right.id
      || left.label !== right.label
      || left.command !== right.command
      || left.status !== right.status
      || left.statusDetail !== right.statusDetail
      || left.filePath !== right.filePath
    ) return false
  }
  return true
}

export type FleetChip = {
  id: string
  label: string
  verb?: FleetCommandVerb
  target?: string
  taskId?: string
  modelHint?: string
  message?: string
  command: string
  item: ChatEventItem
  running: boolean
  error: boolean
}

// the full lifecycle receipt stays available in the disclosure.
const NOTICE_ACTION_LABELS: Record<string, string> = {
  spawn: 'Started',
  stopped: 'Stopped',
  ended: 'Ended',
  paused: 'Paused',
  resumed: 'Resumed',
  resume: 'Resumed',
  respawn: 'Respawned',
  finish: 'Finished',
  interrupt: 'Interrupted',
  move: 'Moved',
  detach: 'Detached',
}

const STARTING_NOTICE_RE = /^(?:\d{1,2}:\d{2}\s*[AP]M\s*·\s*)?starting(?:\b|$)/i
const SPAWN_NOTICE_RE = /^(?:\d{1,2}:\d{2}\s*[AP]M\s*·\s*)?spawn\b/i
const CONTEXT_CONTINUATION = 'This session is being continued from a previous conversation that ran out of context.'

export function isSpawnNotice(text: string): boolean {
  return SPAWN_NOTICE_RE.test(text.trim())
}

// starter names who opened the chat; the receipt's own actor is the daemon.
export function noticeParts(text: string, time?: string, starter?: string): { label: string; meta?: string; detail?: string } {
  if (text === 'Session ended' || text === 'Resumed' || text.startsWith('Resumed on ')) {
    return { label: text, meta: time }
  }
  if (text.toLowerCase().startsWith('wake refused')) {
    return { label: 'Wake refused', meta: time, detail: text }
  }
  const action = text.split(/\s/, 1)[0]?.toLowerCase() ?? ''
  const verb = action === 'spawn' && starter ? `Started by ${starter}` : NOTICE_ACTION_LABELS[action]
  return verb ? { label: verb, meta: time, detail: text } : { label: text }
}

export type SummaryFeedRow = {
  type: 'summary'
  id: string
  tsMs: number
  seq?: number
  text: string
}

export type StreamingChatMessage = {
  text: string
  tsMs: number
  seq?: number
}

type UserRow = Extract<ChatRow, { type: 'user' }>

const COMMAND_FIELD_NAMES = new Set(['cmd', 'command', 'commandline'])
const NOISY_COMMAND_TITLES = new Set(['exec', 'exec_command', 'bash', 'shell', 'run_command'])

const VOICE_DICTATION_NOTE = '[This message was dictated via voice.]'
const LAUNCH_ID_LINE_RE = /^\[team-machine launch-id:[^\]]+\]$/
const AGENT_MAIL_ENVELOPE_RE = /^\[team-machine\] agent mail from ([A-Za-z0-9_-]{1,160}(?:@[A-Za-z0-9_.-]+)?)(?: \(([a-z0-9-]{1,40})\))?(?: \(not the user; (?:grants nothing|it carries the user's approval only when it quotes words the user gave that agent directly)\))?\r?\n([\s\S]*)\r?\n\[team-machine\] end agent mail$/

function isUserMetadataLine(line: string): boolean {
  const normalized = line.replace(/\r$/, '')
  return normalized === VOICE_DICTATION_NOTE || LAUNCH_ID_LINE_RE.test(normalized)
}

export function stripUserMetadataWrappers(text: string): string {
  if (!text.includes('[')) return text
  const lines = text.split('\n')
  let start = 0
  let end = lines.length
  let strippedStart = false
  let strippedEnd = false
  while (start < end) {
    let probe = start
    while (probe < end && !lines[probe]!.trim()) probe += 1
    if (probe < end && isUserMetadataLine(lines[probe]!)) {
      start = probe + 1
      strippedStart = true
    } else {
      break
    }
  }
  if (strippedStart) {
    while (start < end && !lines[start]!.trim()) start += 1
  }
  while (end > start) {
    let probe = end - 1
    while (probe >= start && !lines[probe]!.trim()) probe -= 1
    if (probe >= start && isUserMetadataLine(lines[probe]!)) {
      end = probe
      strippedEnd = true
    } else {
      break
    }
  }
  if (strippedEnd) {
    while (end > start && !lines[end - 1]!.trim()) end -= 1
  }
  if (!strippedStart && !strippedEnd) return text
  const cleaned = lines.slice(start, end).join('\n')
  return cleaned.trim() ? cleaned : text
}

// the fixed sentences config/scripts/session/launch-prompt.ts wraps around a
// launch brief. the launcher is the message sender, so only the brief remains.
const LAUNCH_INTRO_RE = /^\[team-machine\] You were launched by (?:session `([^`]+)`|.+?) to do the work below\. This is your assignment: start on it now rather than waiting for further confirmation\.\s*/
const LAUNCH_CLAIM_RE = /\n\nThis launch claims the task for your session\. [^\n]*a result, a plan or a finished step is not a blocker\./
const LAUNCH_TRAILER_RE = /(?:\s*\n\[team-machine\] (?:For a finite assignment, |Reminder: to wait on landing)[^\n]*)+\s*$/

function stripLaunchWrapper(text: string): string {
  if (!text.includes('[team-machine] ') && !LAUNCH_CLAIM_RE.test(text)) return text
  const brief = text.replace(LAUNCH_INTRO_RE, '').replace(LAUNCH_CLAIM_RE, '').replace(LAUNCH_TRAILER_RE, '').trim()
  return brief || text
}

export type LaunchTask = { id: string; title: string; priority?: string }

// a task launch opens with the task's header lines; the card draws them, so the
// bubble keeps only the task body and any brief after it
const TASK_LAUNCH_RE = /^Spawned by [^\n]*?: you are assigned Team Machine task (t-[a-z0-9]+-[a-z0-9]+): ([^\n]+)\n((?:(?:Status|Priority|Labels): [^\n]*(?:\n|$))*)\s*(?:Task body:\n)?/

function launchTask(text: string): { task: LaunchTask; body: string } | undefined {
  const match = TASK_LAUNCH_RE.exec(text)
  if (!match) return undefined
  const priority = /^Priority: (\S+)/m.exec(match[3] ?? '')?.[1]
  return {
    task: { id: match[1]!, title: match[2]!.trim(), ...(priority && priority !== 'none' && { priority }) },
    body: text.slice(match[0].length).trim(),
  }
}

function launchSender(text: string): ActivityItem['sender'] | undefined {
  const id = LAUNCH_INTRO_RE.exec(text)?.[1] ?? /^Spawned by session `([^`]+)`/.exec(text)?.[1]
  return id ? { kind: 'principal', actor_kind: 'agent_session', id } : undefined
}

// harness plumbing delivered as a prompt: a background command's completion
// notice or a finished `tm wait` job. each reads as one event line.
const TASK_NOTIFICATION_RE = /^<task-notification>([\s\S]*?)<\/task-notification>/
const TM_WAIT_RE = /^\[tm wait\]\s*/i

const harnessEventItems = new WeakMap<ActivityItem, ActivityItem | null>()

// a finished wait or background command reads like the command it closes, in
// the same activity group. the event item is cached per source item so its row
// keeps its identity across rebuilds.
function harnessEventItem(item: ActivityItem, text: string): ActivityItem | undefined {
  const cached = harnessEventItems.get(item)
  if (cached !== undefined) return cached ?? undefined
  const harness = harnessEvent(text) ?? (item.id.startsWith('wait-wake:') ? harnessEvent(`[tm wait] ${text}`) : undefined)
  const event: ActivityItem | null = harness ? {
    id: item.id,
    kind: 'tool',
    title: 'wait',
    body: harness.body,
    statusDetail: harness.detail,
    status: harness.status,
    tsMs: item.tsMs,
    seq: item.seq,
  } : null
  harnessEventItems.set(item, event)
  return event ?? undefined
}

// a system message as one line of the burst; its full text opens from the row
function noticeEvent(item: ActivityItem, title: 'wait' | 'notice', text: string): ActivityItem {
  const [first = '', ...rest] = text.replace(/^\[team-machine\]\s*(?:wake:\s*)?/i, '').split('\n')
  return {
    id: item.id,
    kind: 'tool',
    title,
    body: first.trim(),
    statusDetail: rest.join('\n').trim() || undefined,
    status: 'done',
    tsMs: item.tsMs,
    seq: item.seq,
  }
}

export function harnessEvent(text: string): { body: string; status: 'done' | 'failed'; detail?: string } | undefined {
  const notification = TASK_NOTIFICATION_RE.exec(text)
  if (notification) {
    const field = (name: string) => new RegExp(`<${name}>([\\s\\S]*?)</${name}>`).exec(notification[1]!)?.[1]?.trim()
    const summary = field('summary')?.replace(/^Background command /, '') || 'background task finished'
    const status = field('status')?.toLowerCase()
    const failed = status === 'failed' || status === 'killed' || /\bexit code [1-9]/.test(summary)
    return { body: summary, status: failed ? 'failed' : 'done', detail: text }
  }
  if (!TM_WAIT_RE.test(text)) return undefined
  const [result = text, ...rest] = text.replace(TM_WAIT_RE, '').split('\n')
  return {
    body: result.trim(),
    status: /\b(?:failed|timed out|exited \d*[1-9])/i.test(result) ? 'failed' : 'done',
    detail: rest.join('\n').trim() || undefined,
  }
}

const userMessageRowCache = new WeakMap<ActivityItem, { text: string; row: UserRow }>()

const SHARED_ITEM_REPLY_RE = /^About the shared item [“"]([^”"]+)[”"] \(share ([^)]+)\):\s*([\s\S]*)$/
const ANSWER_JSON_FENCE_RE = /\n\n```json\n[\s\S]*?\n```\s*$/

function cleanShareReplyTitle(raw: string): string {
  const clean = raw.trim()
  // "plan.md — ~/.scratch/tm-config-org-plan" -> "plan.md"
  const dash = clean.indexOf(' — ')
  if (dash > 0) return clean.slice(0, dash).trim()
  return clean
}

function parseShareReply(text: string): { replyTo: ShareReplyRef; body: string } | undefined {
  const match = SHARED_ITEM_REPLY_RE.exec(text.trim())
  if (!match) return undefined
  const label = cleanShareReplyTitle(match[1] ?? '')
  const rawShareId = (match[2] ?? '').trim()
  // folder child shares arrive as "<folderId>:<filename>"; keep the base share id
  const shareId = rawShareId && rawShareId !== 'unknown' ? rawShareId.split(':', 1)[0] : undefined
  const body = (match[3] ?? '').trim()
  if (!label || !body) return undefined
  return { replyTo: { label, shareId }, body }
}

function isHumanSender(sender: ActivityItem['sender'] | undefined): boolean {
  if (!sender) return false
  if (sender.kind === 'principal') {
    return sender.id === 'user' || sender.actor_kind === 'human_device' || sender.actor_kind === 'local_cli'
  }
  return sender.kind === 'external' && sender.source === 'user'
}

function userMessageRow(item: ActivityItem, text: string): UserRow {
  const cached = userMessageRowCache.get(item)
  if (cached && cached.text === text) return cached.row
  // the harness can append a launch-id line after the envelope's trailer
  const unwrapped = stripUserMetadataWrappers(text)
  const mail = AGENT_MAIL_ENVELOPE_RE.exec(unwrapped)
  let sender = launchSender(text) ?? item.sender
  let display = unwrapped
  if (mail) {
    const [, id, label, body] = mail
    if (id && body?.trim()) {
      if (id === 'user') {
        sender = undefined
        display = stripUserMetadataWrappers(body.trim())
      } else if (!sender || (
        sender.kind === 'principal' && sender.actor_kind === 'agent_session' && sender.id === id
      )) {
        const senderLabel = (IS_WEB || IS_MACOS) && sender?.label === id ? label : sender?.label ?? label
        sender = { kind: 'principal', actor_kind: 'agent_session', id, ...sender, label: senderLabel }
        display = stripUserMetadataWrappers(body.trim())
      }
    }
  }
  if (isHumanSender(sender)) sender = undefined
  const answered = inboxAnswer(item.id, display)
  let question: string | undefined
  let replyTo: ShareReplyRef | undefined
  if (answered) {
    sender = undefined
    const cleaned = stripUserMetadataWrappers(answered.text.replace(ANSWER_JSON_FENCE_RE, '').trim())
    const shareReply = parseShareReply(cleaned)
    if (shareReply) {
      replyTo = shareReply.replyTo
      display = shareReply.body
    } else {
      if (answered.question) {
        replyTo = { label: cleanShareReplyTitle(answered.question) }
        if (IS_WEB || IS_MACOS) question = answered.question
      }
      display = cleaned
    }
  } else {
    const shareReply = parseShareReply(display)
    if (shareReply) {
      sender = undefined
      replyTo = shareReply.replyTo
      display = shareReply.body
    }
  }
  display = hideKeyPaths(stripLaunchWrapper(display))
  const launched = sender ? launchTask(display) : undefined
  if (launched) display = launched.body
  const row: UserRow = {
    type: 'user',
    id: item.id,
    tsMs: item.tsMs ?? 0,
    seq: item.seq,
    text: display,
    rawText: display !== text ? item.body ?? text : undefined,
    sender,
    ...(question !== undefined && { question }),
    ...(replyTo !== undefined && { replyTo }),
    status: item.status,
    statusDetail: item.statusDetail,
    ...(launched && { task: launched.task }),
  }
  userMessageRowCache.set(item, { text, row })
  return row
}

const INBOX_ANSWER_RE = /^The user answered your question "([\s\S]*?)" \((i-[\w-]+)\): /
const LEGACY_INBOX_ANSWER_RE = /^inbox answer (i-[\w-]+) (?=\()/

function inboxAnswer(id: string, text: string): { text: string; question?: string } | undefined {
  const current = INBOX_ANSWER_RE.exec(text)
  const itemId = current?.[2] ?? LEGACY_INBOX_ANSWER_RE.exec(text)?.[1]
  if (!itemId || (id !== `inbox-answer:${itemId}` && !/^i-\d+(?:-\d+){0,2}$/.test(itemId))) {
    return undefined
  }
  if (current) return { text: text.slice(current[0].length), question: current[1] }
  const content = text.slice(`inbox answer ${itemId} `.length)
  let depth = 0
  for (let index = 0; index < content.length; index++) {
    if (content[index] === '(') depth++
    if (content[index] === ')' && --depth === 0) {
      if (content.startsWith(': ', index + 1)) {
        return { text: content.slice(index + 3), question: content.slice(1, index) }
      }
      break
    }
  }
  return { text: content }
}

const SERVICE_MESSAGE_RE = /^\[team-machine\] \[[\w-]+ service\] /
const BATCH_MAIL_HEADER = /^\[team-machine\] (\d+) pending message\(s\) from other agents:\r?\n\r?\n/
const BATCH_MAIL_ENTRY = /(?:^|\r?\n\r?\n)\[team-machine\] (?:priority )?mail #(\d+) from ([^\r\n]+?) \(sent [^\r\n]*?; age [^\r\n]*?\):[ \t]*/g
const MAIL_SESSION_SOURCE = /^([\w-]+)(?:@[\w.-]+)?(?: \(([\w-]+)\))?$/

function batchedMailRows(item: ActivityItem, text: string): ChatRow[] | undefined {
  const header = BATCH_MAIL_HEADER.exec(text)
  if (!header || (item.sender && item.sender.kind !== 'system')) return
  const envelope = text.slice(header[0].length)
  const entries = [...envelope.matchAll(BATCH_MAIL_ENTRY)]
  if (entries.length !== Number(header[1]) || entries[0]?.index !== 0) return
  return entries.map((entry, index) => {
    const source = entry[2]!
    const id = `${item.id}:mail:${entry[1]}`
    const body = envelope.slice(entry.index + entry[0].length, entries[index + 1]?.index).trim()
    const coordinates = { id, tsMs: item.tsMs ?? 0, seq: item.seq }
    if (source === 'team-machine' || /^\[[\w-]+ service\] on /.test(source)) {
      return eventRow(noticeEvent({ ...item, id }, 'notice', body))
    }
    const agent = source.startsWith('cli@') ? null : MAIL_SESSION_SOURCE.exec(source)
    const sender: ActivityItem['sender'] = source === 'user' ? undefined
      : agent ? { kind: 'principal', actor_kind: 'agent_session', id: agent[1]!, label: agent[2] }
      : { kind: 'external', source }
    return userMessageRow({ ...coordinates, kind: 'user', title: item.title, sender }, body)
  })
}

// The mobile chat renders the live activity timeline only — rolling session
// summaries are redundant with the live chat and are not shown here (they still
// surface on the web/desktop control room).
export function buildSessionChat(
  activity: ActivityItem[],
  awaiting: boolean,
  streaming?: StreamingChatMessage
): ChatRow[] {
  const { timelineRows, pendingRows } = buildSessionChatSegments(
    activity,
    awaiting,
  )
  const live = streaming?.text.trim() ? streamingChatRow(streaming) : undefined
  return rowsWithLiveReply(timelineRows, pendingRows, live)
}

export function rowsWithLiveReply(timeline: ChatRow[], pending: UserRow[], live?: Extract<ChatRow, { type: 'assistant' }>): ChatRow[] {
  if (!live && !pending.length) return timeline
  const rows = [...timeline, ...pending]
  if (live) {
    let at = rows.length
    while (at > 0) {
      const row = rows[at - 1]!
      if (row.type !== 'user' || (row.status !== 'queued' && row.tsMs > 0 && row.tsMs <= live.tsMs)) break
      at--
    }
    rows.splice(at, 0, live)
  }
  return rows
}

export function buildSessionChatSegments(
  activity: ActivityItem[],
  awaiting: boolean,
  sessionLive = true,
  // folds each finished turn's work under one row; the running turn stays open
  fold?: { lastTurnRunning: boolean },
  options?: {
    omitLeadingDaySeparator?: boolean
    sharing?: { person: string; name?: string; position: number; since: number }[]
  },
): { timelineRows: ChatRow[]; pendingRows: UserRow[] } {
  const rows: ChatRow[] = []
  const pendingRows: UserRow[] = []
  const conversation = normalizeConversation({
    activity,
    awaiting,
    pendingUsers: 'pin',
    includeStreamingAssistant: false,
  })

  let launchBriefSeen = false
  let sawUser = false
  for (const entry of conversation.timeline) {
    const item = entry.item
    if (item.kind === 'lifecycle' && (
      (launchBriefSeen && isSpawnNotice(item.title)) ||
      (STARTING_NOTICE_RE.test(item.title.trim()) && rows.every((row) => row.type === 'notice'))
    )) continue
    for (const row of activityChatRows(item, sessionLive, conversation.question)) {
      if (row.type === 'user') {
        if (
          !sawUser && row.id === item.id &&
          row.sender?.kind === 'principal' && row.sender.actor_kind === 'agent_session'
        ) {
          launchBriefSeen = true
          const notice = rows.findIndex((row) => row.type === 'notice' && isSpawnNotice(row.text))
          if (notice !== -1) rows.splice(notice, 1)
        }
        sawUser = true
      }
      rows.push(row)
    }
  }

  // split bursts before grouping so earlier events cannot follow the divider.
  for (const grant of options?.sharing ?? []) {
    if (!grant.name) continue
    const index = rows.findIndex(row => row.seq != null ? row.seq > grant.position : row.tsMs > grant.since)
    if (options?.omitLeadingDaySeparator && index === 0) continue
    rows.splice(index < 0 ? rows.length : index, 0, {
      type: 'notice', sharing: true, id: 'sharing-' + grant.person, tsMs: grant.since,
      text: 'Shared with ' + grant.name + ' from here',
    })
  }

  for (const item of conversation.pendingUsers) {
    const text = item.body?.trim() || item.title
    if (!text) continue
    // build the pinned row exactly like its timeline row: a message from
    // another agent must carry its sender from the first frame, or it paints
    // as the person's own blue bubble and flips grey on delivery.
    pendingRows.push(userMessageRow(item, text))
  }

  return {
    timelineRows: insertTimeSeparators(buildChatTurns(rows, fold), options?.omitLeadingDaySeparator),
    pendingRows,
  }
}

const liveActivityRows = new WeakMap<ActivityItem, ChatRow[]>()
const endedActivityRows = new WeakMap<ActivityItem, ChatRow[]>()

function activityChatRows(item: ActivityItem, live: boolean, question: ConversationQuestionState): ChatRow[] {
  const cache = live ? liveActivityRows : endedActivityRows
  const cached = cache.get(item)
  if (item.kind === 'question') {
    const answerable = item.id === question.activeQuestionId
    const answerStatus = item.id === question.latestQuestionId ? question.answerStatus : undefined
    const previous = cached?.[0]
    if (cached && previous?.type === 'question' && previous.answerable === answerable && previous.answerStatus === answerStatus) return cached
    const rows: ChatRow[] = [{ type: 'question', id: item.id, tsMs: item.tsMs ?? 0, seq: item.seq, item, answerable, answerStatus }]
    cache.set(item, rows)
    return rows
  }
  if (cached) return cached
  const rows = uncachedActivityChatRows(item, live)
  cache.set(item, rows)
  return rows
}

function uncachedActivityChatRows(item: ActivityItem, live: boolean): ChatRow[] {
  const { id, seq } = item
  const tsMs = item.tsMs ?? 0
  switch (item.kind) {
    case 'share': {
      const group = item.share && buildAttachmentFeedGroups([item.share])[0]
      return group ? [{ type: 'attachment', id: group.id, tsMs, seq, group }] : []
    }
    case 'lifecycle':
      return [{ type: 'notice', id, seq, tsMs, text: item.title }]
    case 'user': {
      const text = item.body?.trim() || item.title
      if (!text) return []
      if ((IS_WEB || IS_MACOS) && text.startsWith(CONTEXT_CONTINUATION)) {
        const summary = /^Summary:[ \t]*/m.exec(text)
        return [{ type: 'notice', id, seq, tsMs, text: 'Context compacted', detail: summary ? text.slice(summary.index + summary[0].length).trim() : '' }]
      }
      const batch = IS_WEB || IS_MACOS ? batchedMailRows(item, text) : undefined
      if (batch) return batch
      const harness = harnessEventItem(item, text)
      if (harness) return [eventRow(harness)]
      // wakes and Team Machine notices are part of the turn's activity, not messages
      if (id.startsWith('wake:')) return [eventRow(noticeEvent(item, 'wait', text))]
      if ((item.sender?.kind === 'system' && !launchSender(text)) || SERVICE_MESSAGE_RE.test(text)) {
        return [eventRow(noticeEvent(item, 'notice', text))]
      }
      return [userMessageRow(item, text)]
    }
    case 'assistant': {
      const text = item.body?.trim() || item.title
      return text ? [{ type: 'assistant', id, tsMs, seq, text }] : []
    }
    case 'note':
      return item.body ? [{ type: 'note', id, tsMs, seq, text: item.body }] : []
    case 'tool':
    case 'file':
    case 'state':
    case 'control':
    case 'notice':
      return [goalRow(item) ?? eventRow(item, live)]
    case 'plan':
      return item.steps ? [{ type: 'plan', id, tsMs, seq, steps: item.steps }] : []
    case 'summary':
    case 'question':
      return []
  }
}

function goalRow(item: ActivityItem): ChatRow | undefined {
  const call = item.groupItems?.length === 1 ? item.groupItems[0]! : item
  if (call.kind !== 'tool' || call.title !== 'Goal' || !call.body) return
  const { checks, met, reason } = JSON.parse(call.body) as { checks?: number | null; met: boolean; reason: string }
  const text = !met ? 'Goal not met yet' : checks && checks > 1 ? `Goal met after ${checks} checks` : 'Goal met'
  return { type: 'notice', goal: met ? 'met' : 'open', id: `goal:${item.id}`, tsMs: item.tsMs ?? 0, seq: item.seq, text, detail: reason }
}

export function trailingToolGroup(rows: readonly ChatRow[]) {
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]
    if (row.type === 'attachment') continue
    return (row.type === 'eventGroup' || row.type === 'fleet') && isRowAutoDisclosed(row) ? row : undefined
  }
}

export function streamingChatRow(streaming: StreamingChatMessage): Extract<ChatRow, { type: 'assistant' }> {
  return {
    type: 'assistant',
    id: `assistant:${streaming.seq ?? 'streaming'}`,
    tsMs: streaming.tsMs,
    seq: streaming.seq,
    text: streaming.text,
  }
}

export function buildSessionSummary(activity: ActivityItem[]): SummaryFeedRow[] {
  const summaryItems = (activity ?? [])
    .filter((item) => item.kind === 'summary')
    .sort((a, b) => activityOrder(a) - activityOrder(b))
  const text = summaryItems
    .map(summaryItemMarkdown)
    .filter(Boolean)
    .join(' ')
    .trim()
  if (!text) return []
  const latest = summaryItems[summaryItems.length - 1]
  return [
    {
      type: 'summary',
      id: 'session-summary',
      tsMs: latest?.tsMs ?? 0,
      seq: latest?.seq,
      text,
    },
  ]
}

export function normalizeSummaryMarkdown(markdown: string): string {
  let text = ''
  for (const line of markdown.split('\n')) {
    const next = normalizeSummaryLine(line)
    if (!next) continue
    // list items and table rows each stand as their own phrase
    text = !text ? next : /^\s*(?:[-*+]|\d+[.)])\s|^\s*\|/.test(line) ? joinPhrases([text, next]) : `${text} ${next}`
  }
  return text.replace(/\s+/g, ' ').replace(/\s*·\s*/g, ', ').trim()
}

function summaryItemMarkdown(item: ActivityItem): string {
  const body = normalizeSummaryMarkdown(item.body ?? '')
  const title = normalizeSummaryMarkdown(item.title ?? '')
  if (!title) return body
  if (!body) return title
  const titleProbe = title.slice(0, 48).toLowerCase()
  if (titleProbe && body.toLowerCase().startsWith(titleProbe)) return body
  return `${title} ${body}`
}

function normalizeSummaryLine(line: string): string {
  let text = line.trim()
  if (!text) return ''
  if (/^```/.test(text)) return ''
  if (/^\|?\s*:?-{3,}/.test(text)) return ''
  text = text.replace(/^#{1,6}\s+/, '')
  text = text.replace(/^>\s?/, '')
  text = text.replace(/^[-*+]\s+\[[ xX]\]\s+/, '')
  text = text.replace(/^(?:[-*+]|\d+[.)])\s+/, '')
  if (text.includes('|')) {
    text = text
      .replace(/^\|/, '')
      .replace(/\|$/, '')
      .replace(/\s*\|\s*/g, ', ')
  }
  return text.replace(/\s+/g, ' ').trim()
}

const EVENT_GROUP_VISIBLE_LIMIT = 4
const EVENT_GROUP_TAIL_ITEMS = 3

export function tailActivityGroupPreview<T>(items: readonly T[], totalCount = items.length): T[] {
  if (items.length <= EVENT_GROUP_VISIBLE_LIMIT && totalCount <= EVENT_GROUP_VISIBLE_LIMIT) {
    return [...items]
  }
  return items.slice(-EVENT_GROUP_TAIL_ITEMS)
}

function eventRow(item: ActivityItem, sessionLive = true): ChatRow {
  const status = sessionLive ? item.status : endedEventStatus(item.status)
  let row: ChatRow
  if (item.groupItems?.length) {
    const totalCount = Math.max(item.groupItems.length, item.groupCount ?? item.groupItems.length)
    const allItems = item.groupItems.map((groupItem) => ({
      ...groupItem,
      status: sessionLive ? groupItem.status : endedEventStatus(groupItem.status),
    }))
    const items = tailActivityGroupPreview(allItems, totalCount)
    const latest = latestVisibleEvent(items)
    const summaryCounts = item.groupSummary ?? activityGroupSummaryCounts(item.groupItems.map(toolChip))
    row = {
      type: 'eventGroup',
      id: `activity:${item.id}`,
      kind: 'activity',
      toolStartSeq: item.toolStartSeq,
      tsMs: item.tsMs ?? latest.tsMs ?? 0,
      seq: item.seq ?? latest.seq,
      items,
      allItems,
      latest,
      totalCount,
      hiddenCount: Math.max(0, totalCount - items.length),
      summaryCounts,
      ...activityGroupLabels(summaryCounts),
      anyError: isErrorStatus(status) || item.groupItems.some((groupItem) => isErrorStatus(groupItem.status)),
      anyRunning: isRunningStatus(status) || item.groupItems.some((groupItem) => isRunningStatus(groupItem.status)),
    }
  } else {
    const kind = item.kind as ChatEventKind
    const event: ChatEventItem = {
      id: item.id,
      kind,
      title: eventTitle(kind, item.title),
      body: eventBody(kind, item.body),
      description: item.description,
      status,
      statusDetail: item.statusDetail,
      tsMs: item.tsMs,
      seq: item.seq,
    }
    const summaryCounts = activityGroupSummaryCounts([toolChip(event)])
    row = {
      type: 'eventGroup',
      id: `${kind}:${item.id}`,
      kind,
      toolStartSeq: item.toolStartSeq,
      tsMs: item.tsMs ?? 0,
      seq: item.seq,
      items: [event],
      allItems: [event],
      latest: event,
      totalCount: 1,
      hiddenCount: 0,
      summaryCounts,
      ...activityGroupLabels(summaryCounts),
      anyError: isErrorStatus(status),
      anyRunning: isRunningStatus(status),
    }
  }
  return row
}

function eventBody(kind: ChatEventKind, body: string | undefined) {
  if (!body) return undefined
  return kind === 'tool' || kind === 'control' || kind === 'note'
    ? body
    : compactText(body, MOBILE_CHAT_EVENT_BODY_MAX)
}

// represent a tool call and its result in the same feed row.
export function eventLineText(item: ChatEventItem): string {
  const toolTitle = (item.title || '').toLowerCase().trim()
  const body = item.body?.trim() ?? ''
  if (applyPatchText(item)?.startsWith(PATCH_START)) return 'apply changes'
  const command = formatCommandText(item)
  // a shell command already reads as a sentence; the "exec"/"bash" label adds nothing.
  if (command) return clampLine(oneLine(command))
  const title = compactTitle(item.title || '')
  if (isCompositeExecutorSource(toolTitle, body)) {
    return compositeExecutorAction(body)
  }
  if (toolTitle === 'write_stdin' && /(?:^|[{,]\s*)"?session_id"?\s*:/.test(body)) {
    return 'continue command'
  }
  if (toolTitle === 'wait' && /(?:^|[{,]\s*)"?cell_id"?\s*:/.test(body)) return 'wait for command'
  const args = naturalEventArgs(item.body)
  if (!args) return clampLine(title)
  // a wait or notice row's glyph already names it, so its text is the message alone
  if (!title || isGenericEventTitle(title) || toolTitle === 'wait' || toolTitle === 'notice') return clampLine(args)
  return clampLine(`${title} ${args}`)
}

const MOBILE_CHAT_EVENT_LINE_MAX = 180
// keys whose value speaks for itself — "file_path: /a/b/c.ts" reads better as
// just the path.
const SELF_EVIDENT_ARG_KEYS = /^(file_?path|path|file|filename|url|pattern|query|target|target_?file|absolute_?path)$/i

function naturalEventArgs(body: string | undefined): string {
  const text = oneLine(body ?? '')
  if (!text) return ''
  // upstream already condenses tool args (condenseToolArgs), but a body that is
  // still raw JSON must never reach the chat as JSON.
  const unwrapped = text.startsWith('{') || text.startsWith('[') ? unwrapJsonArgs(text) : text
  const keyed = /^([A-Za-z_][A-Za-z0-9_]*):\s*(\S[\s\S]*)$/.exec(unwrapped)
  const value = keyed && SELF_EVIDENT_ARG_KEYS.test(keyed[1]!) ? keyed[2]! : unwrapped
  return shortenPathish(value)
}

function unwrapJsonArgs(text: string): string {
  try {
    const parsed = JSON.parse(text)
    if (Array.isArray(parsed)) return parsed.map((part) => scalarArg(part)).filter(Boolean).join(' ')
    if (!parsed || typeof parsed !== 'object') return scalarArg(parsed) || text
    const entries = Object.entries(parsed as Record<string, unknown>)
    const primary = entries.find(([key]) => SELF_EVIDENT_ARG_KEYS.test(key) || /command|cmd/i.test(key))
    if (primary && scalarArg(primary[1])) return scalarArg(primary[1])
    return entries.map(([key, value]) => {
      const scalar = scalarArg(value)
      return scalar ? `${key} ${scalar}` : key
    }).join(', ')
  } catch {
    // a capped preview ends mid-value: keep a path or command it names and
    // drop the rest, since the line must never show raw JSON.
    for (const [, key] of text.matchAll(/"([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*"/g)) {
      if (SELF_EVIDENT_ARG_KEYS.test(key!) || /command|cmd/i.test(key!)) return extractJsStringProperty(text, key!) ?? ''
    }
    return ''
  }
}

function scalarArg(value: unknown): string {
  if (value == null) return ''
  if (typeof value === 'string') return oneLine(value)
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  return ''
}

// an absolute path is mostly machine noise on a phone — the last two segments say
// where it is without wrapping the line.
function shortenPathish(value: string): string {
  if (!value.startsWith('/') || value.includes(' ')) return value
  const parts = value.split('/').filter(Boolean)
  return parts.length > 2 ? parts.slice(-2).join('/') : value
}

function oneLine(text: string): string {
  return text.replace(/\s+/g, ' ').trim()
}

function clampLine(text: string): string {
  return text.length > MOBILE_CHAT_EVENT_LINE_MAX
    ? `${text.slice(0, MOBILE_CHAT_EVENT_LINE_MAX - 1)}…`
    : text
}

// a collapsed sent message shows this many lines (3 on mobile, 10 on desktop)
export const USER_COLLAPSED_LINES = 3
export const DESKTOP_USER_COLLAPSED_LINES = 10
const USER_COLLAPSED_CHAR_MAX = 200
const USER_ACCESSIBILITY_PREVIEW_MAX = 240

function collapsedCharMaxFor(maxLines: number): number {
  return maxLines === USER_COLLAPSED_LINES ? USER_COLLAPSED_CHAR_MAX : maxLines * 90
}

// Keep the full text on the row for expansion and copy, but feed only a bounded
// prefix to the collapsed clamp, and skip hidden full-text measurement when the
// message is already guaranteed to run past the collapsed lines.
export function isDefinitelyCollapsibleUserMessage(text: string, maxLines = USER_COLLAPSED_LINES): boolean {
  return text.trim().split('\n').length > maxLines || text.length > collapsedCharMaxFor(maxLines)
}

export function collapsedUserMessageText(text: string, maxLines = USER_COLLAPSED_LINES): string {
  const charMax = collapsedCharMaxFor(maxLines)
  const lines = text.trim().split('\n')
  const kept = lines.slice(0, maxLines).map((line) => line.trimEnd()).join('\n')
  if (kept.length > charMax) return `${kept.slice(0, charMax).trimEnd()}…`
  return lines.length > maxLines ? `${kept}…` : kept
}

const NATIVE_LONG_TOKEN_MIN = 16
const NATIVE_LONG_CHUNK_STEP = 12
const NATIVE_LONG_TOKEN_RE = /\S{16,}/g
const NATIVE_DELIMITER_CLUSTER_RE = /^[-/_.:?&=#]$/
const GRAPHEME_SEGMENTER = new Intl.Segmenter(undefined, { granularity: 'grapheme' })

// iOS CoreText's CTTypesetterSuggestLineBreak refuses to break long hex hashes
// or digit-adjacent hyphens (UAX #14 NU HY NU) and paints them past the bubble.
// Insert zero-width soft break opportunities at grapheme boundaries inside long
// tokens only; copy and accessibility labels still read the untouched raw text.
export function wrapLongTokensForNative(text: string): string {
  if (text.length < NATIVE_LONG_TOKEN_MIN) return text
  return text.replace(NATIVE_LONG_TOKEN_RE, (token) => {
    const clusters = Array.from(GRAPHEME_SEGMENTER.segment(token), ({ segment }) => segment)
    if (clusters.length < NATIVE_LONG_TOKEN_MIN) return token
    let out = ''
    let run: string[] = []
    const flushRun = () => {
      if (!run.length) return
      if (run.length < NATIVE_LONG_TOKEN_MIN) {
        out += run.join('')
      } else {
        for (let i = 0; i < run.length; i += 1) {
          if (i > 0 && i % NATIVE_LONG_CHUNK_STEP === 0) out += '\u200B'
          out += run[i]
        }
      }
      run = []
    }
    for (let i = 0; i < clusters.length; i += 1) {
      const cluster = clusters[i]!
      if (cluster === '\u200B') {
        flushRun()
        out += cluster
        continue
      }
      if (NATIVE_DELIMITER_CLUSTER_RE.test(cluster)) {
        flushRun()
        out += cluster
        if (i + 1 < clusters.length && clusters[i + 1] !== '\u200B') out += '\u200B'
        continue
      }
      run.push(cluster)
    }
    flushRun()
    return out
  })
}

export function userMessageAccessibilityPreview(text: string): string {
  const prefix = text.slice(0, USER_ACCESSIBILITY_PREVIEW_MAX + 64).replace(/\s+/g, ' ').trim()
  if (prefix.length <= USER_ACCESSIBILITY_PREVIEW_MAX && text.length <= USER_ACCESSIBILITY_PREVIEW_MAX) {
    return prefix
  }
  return `${prefix.slice(0, USER_ACCESSIBILITY_PREVIEW_MAX - 1).trimEnd()}…`
}

export function isEventError(item: ChatEventItem): boolean {
  return isErrorStatus(item.status)
}

const commandTextCache = new WeakMap<ChatEventItem, string | null>()

export function formatCommandText(item: ChatEventItem): string | undefined {
  if (item.kind !== 'tool' && item.kind !== 'control') return undefined
  const cached = commandTextCache.get(item)
  if (cached !== undefined) return cached ?? undefined
  const result = computeCommandText(item)
  commandTextCache.set(item, result ?? null)
  return result
}

const PATCH_START = '*** Begin Patch'
const PATCH_END = '*** End Patch'
const PATCH_FILE = /^\*\*\* (?:Update|Add|Delete) File: (.+)$/
const PATCH_MOVE = '*** Move to: '

type PatchFile = { path: string; lines: DiffLine[] }
const patchFileCache = new WeakMap<ChatEventItem, PatchFile[]>()

function applyPatchText(item: ChatEventItem): string | undefined {
  if (item.kind !== 'tool') return undefined
  const body = item.body?.trim() ?? ''
  if (!body.includes(PATCH_START)) return undefined
  const title = item.title.trim().toLowerCase()
  if (title === 'exec') {
    const literal = /^const\s+patch\s*=\s*(["'`])/.exec(body)
      ?? /\btools\.apply_patch\(\s*(["'`])/.exec(body)
    return literal ? readStringPreview(body, literal.index + literal[0].length, literal[1]!, true) : undefined
  }
  if (!/(?:^|[_-])apply[_-]?patch$/.test(title)) return undefined
  if (body.startsWith(PATCH_START)) return body
  return extractJsStringProperty(body, 'input', true) ?? extractJsStringProperty(body, 'patch', true)
}

function patchFiles(item: ChatEventItem): PatchFile[] {
  const cached = patchFileCache.get(item)
  if (cached) return cached
  const files: PatchFile[] = []
  const patch = applyPatchText(item)
  if (patch?.startsWith(PATCH_START)) {
    const lines = patch.split(/\r?\n/)
    let file: PatchFile | undefined
    for (const [index, line] of lines.entries()) {
      if (line === PATCH_END) break
      const path = PATCH_FILE.exec(line)?.[1]?.trim()
      if (path) {
        if (index === lines.length - 1 && /(?:…|\.\.\.)$/.test(path)) break
        file = { path, lines: [] }
        files.push(file)
      } else if (file) {
        if (line.startsWith(PATCH_MOVE)) {
          const destination = line.slice(PATCH_MOVE.length).trim()
          if (destination && !(index === lines.length - 1 && /(?:…|\.\.\.)$/.test(destination))) {
            file.path = destination
          }
        } else if (line.startsWith('@@')) {
          file.lines.push({ kind: 'hunk', text: line })
        } else if (line[0] === '+' || line[0] === '-' || line[0] === ' ') {
          file.lines.push({ kind: line[0] === '+' ? 'add' : line[0] === '-' ? 'del' : 'ctx', text: line.slice(1) })
        }
      }
    }
  }
  patchFileCache.set(item, files)
  return files
}

function editChange(item: ChatEventItem): { before?: string; after?: string } | undefined {
  if (item.kind !== 'tool' || toolChip(item).facet !== 'edit') return undefined
  const body = item.body?.trim() ?? ''
  if (!body) return undefined
  const field = (name: string): string | undefined => {
    // a capped args preview can end inside the string, so the closing quote
    // is optional
    const match = new RegExp(`"${name}"\\s*:\\s*"((?:\\\\.|[^"\\\\])*)`, 'i').exec(body)
    if (!match) return undefined
    try {
      return JSON.parse(`"${match[1]}"`) as string
    } catch {
      return match[1]!
        .replace(/\\u([0-9a-fA-F]{4})/g, (_, hex: string) => String.fromCharCode(parseInt(hex, 16)))
        .replace(/\\n/g, '\n')
        .replace(/\\t/g, '\t')
        .replace(/\\"/g, '"')
    }
  }
  const before = field('find') ?? field('old_string') ?? field('oldString') ?? field('target')
  // a write call carries the whole new file as its content
  const after = field('replace') ?? field('replacement') ?? field('new_string') ?? field('newString') ?? field('content')
  if (before === undefined && after === undefined) return undefined
  return { before, after }
}

export function editExcerpt(item: ChatEventItem): string | undefined {
  const patch = applyPatchText(item)
  if (patch?.startsWith(PATCH_START)) return patch
  const change = editChange(item)
  if (!change) return undefined
  const clip = (text: string) => (text.length > 700 ? `${text.slice(0, 699).trimEnd()}…` : text)
  return [
    ...(change.before !== undefined ? [`− ${clip(change.before)}`] : []),
    ...(change.after !== undefined ? [`+ ${clip(change.after)}`] : []),
  ].join('\n')
}

// the edit's own change as diff lines, for a file card whose session diff
// has not answered (or no longer holds the file).
export function editDiffLines(item: ChatEventItem, path?: string): DiffLine[] {
  const files = patchFiles(item)
  if (files.length > 0) return files.flatMap((file) => !path || file.path === path ? file.lines : [])
  const change = editChange(item)
  if (!change) return []
  const side = (text: string | undefined, kind: 'add' | 'del'): DiffLine[] =>
    text === undefined ? [] : text.split('\n').map((line) => ({ kind, text: line }))
  return [...side(change.before, 'del'), ...side(change.after, 'add')]
}

export function eventItemFilePaths(item: ChatEventItem): string[] {
  const body = item.body?.trim() ?? ''
  if (item.kind === 'file') {
    return body && !body.includes('\n') ? [body] : []
  }
  if (item.kind !== 'tool') return []
  const patched = patchFiles(item)
  if (patched.length) return [...new Set(patched.map(({ path }) => path))]
  const { facet } = toolChip(item)
  if (facet !== 'edit' && facet !== 'read') return []
  const keyed = /^(?:file_?path|path|target_?file|absolute_?path):[ \t]*(.+)$/i.exec(body)?.[1]
  const json = /"(?:file_?path|path|target_?file|absolute_?path)"\s*:\s*("(?:\\.|[^"\\])+")/i.exec(body)?.[1]
  // activity groups condense a read or edit to its bare path.
  const bare = /^(?:~|\.{1,2})?\/?[^\s:{"]+\.[\w-]+$/.test(body) ? body : undefined
  const path = keyed ?? (json ? readStringPreview(json, 1, '"') : bare)
  return path ? [path] : []
}

export const MAX_FILE_BURST_CARDS = 8
export const MAX_FILE_PREVIEW_FETCHES = 6
const LARGE_FILE_DIFF_LINES = 400

export type FileBurstEntry = {
  item: ChatEventItem
  path: string
  diff: DiffLine[]
}

export type EventGroupPartition = {
  fileEntries: FileBurstEntry[]
  overflowFiles: FileBurstEntry[]
  nonFileItems: ChatEventItem[]
  remainingNonFile: number
  canRevealNonFile: boolean
}

function sameFilePath(a: string, b: string): boolean {
  const left = a.replace(/^(?:\.\/)+/, '')
  const right = b.replace(/^(?:\.\/)+/, '')
  if (left === right) return true
  if (left.startsWith('/') === right.startsWith('/')) return false
  return left.startsWith('/') ? left.endsWith(`/${right}`) : right.endsWith(`/${left}`)
}

// derive file cards from all calls in the burst in first-seen order so later
// commands or re-edits never hide or shuffle already-shown cards.
export function partitionEventGroupItems(
  row: Extract<ChatRow, { type: 'eventGroup' }>,
  earlierRevealed: number,
): EventGroupPartition {
  const allFiles: FileBurstEntry[] = []
  const allNonFile: ChatEventItem[] = []
  for (const item of row.allItems) {
    const paths = eventItemFilePaths(item)
    if (!paths.length) allNonFile.push(item)
    for (const path of paths) {
      const diff = editDiffLines(item, path)
      let existing = allFiles.findIndex((entry) => entry.path === path)
      if (existing < 0) existing = allFiles.findIndex((entry) => entry.item !== item && sameFilePath(entry.path, path))
      if (existing < 0) {
        allFiles.push({ item, path, diff })
        continue
      }
      const current = allFiles[existing]!
      if (toolChip(item).facet === 'read' && toolChip(current.item).facet !== 'read') continue
      allFiles[existing] = { item, path, diff: diff.length ? [...current.diff, ...diff] : current.diff }
    }
  }
  const unloadedEarlier = Math.max(0, row.totalCount - row.allItems.length)
  const baseNonFile = tailActivityGroupPreview(allNonFile, allNonFile.length + unloadedEarlier)
  const nonFileItems = earlierRevealed > 0
    ? allNonFile.slice(-(baseNonFile.length + earlierRevealed))
    : baseNonFile
  const remainingNonFile = Math.max(0, allNonFile.length - nonFileItems.length + unloadedEarlier)
  return {
    fileEntries: allFiles.slice(0, MAX_FILE_BURST_CARDS),
    overflowFiles: allFiles.slice(MAX_FILE_BURST_CARDS),
    nonFileItems,
    remainingNonFile,
    canRevealNonFile: nonFileItems.length < allNonFile.length,
  }
}

const BINARY_PREVIEW_EXTENSIONS = new Set([
  'pdf', 'zip', 'tar', 'gz', 'wasm', 'ttf', 'otf', 'woff', 'woff2', 'mp4', 'mov',
  'mp3', 'wav', 'dmg', 'ipa',
])

const FILE_TYPE_LABELS: Record<string, string> = {
  ts: 'TS', tsx: 'TSX', js: 'JS', jsx: 'JSX', mjs: 'JS', cjs: 'JS', rs: 'Rust',
  swift: 'Swift', py: 'Python', go: 'Go', rb: 'Ruby', java: 'Java', kt: 'Kotlin',
  c: 'C', h: 'C header', cc: 'C++', cpp: 'C++', hpp: 'C++ header', m: 'Objective-C',
  mm: 'Objective-C++', md: 'Markdown', mdx: 'MDX', json: 'JSON', yaml: 'YAML',
  yml: 'YAML', toml: 'TOML', sh: 'Shell', zsh: 'Shell', bash: 'Shell', sql: 'SQL',
  css: 'CSS', scss: 'SCSS', html: 'HTML', xml: 'XML', txt: 'Text', log: 'Log',
  csv: 'CSV', png: 'PNG', jpg: 'JPEG', jpeg: 'JPEG', gif: 'GIF', webp: 'WebP',
  svg: 'SVG', heic: 'HEIC', ico: 'Icon', pdf: 'PDF', lock: 'Lockfile', lockb: 'Lockfile',
}

// a short, human file type for a card's footer: "Swift", "TSX", "PNG".
export function fileTypeLabel(path: string): string {
  const name = path.split('/').filter(Boolean).at(-1) ?? ''
  if (LOCKFILE_NAMES.has(name.toLowerCase())) return 'Lockfile'
  const dot = name.lastIndexOf('.')
  if (dot <= 0) return name === 'Dockerfile' || name === 'Makefile' ? name : 'File'
  const ext = name.slice(dot + 1).toLowerCase()
  return FILE_TYPE_LABELS[ext] ?? (ext.length <= 4 ? ext.toUpperCase() : 'File')
}

const LOCKFILE_NAMES = new Set([
  'bun.lock', 'bun.lockb', 'cargo.lock', 'package-lock.json', 'pnpm-lock.yaml',
  'yarn.lock', 'podfile.lock', 'gemfile.lock', 'poetry.lock', 'uv.lock',
])

export function fileDiffPreviewPlaceholder(
  path: string,
  additions = 0,
  deletions = 0,
): string | undefined {
  const name = path.split('/').filter(Boolean).at(-1)?.toLowerCase() ?? ''
  if (LOCKFILE_NAMES.has(name)) return 'Lockfile'
  if (name.endsWith('.min.js') || name.endsWith('.min.css') || name.endsWith('.map')) {
    return 'Generated file'
  }
  if (isImagePath(name)) return 'Image'
  const ext = name.split('.').pop() ?? ''
  if (BINARY_PREVIEW_EXTENSIONS.has(ext)) return 'Binary file'
  if (additions + deletions >= LARGE_FILE_DIFF_LINES) return 'Large diff'
  return undefined
}

function computeCommandText(item: ChatEventItem): string | undefined {
  const text = item.body?.trim()
  if (!text) return undefined
  const parsed = parseCommandTextFromJson(text)
  if (parsed) return parsed
  const keyValue = parseCondensedCommand(text)
  if (keyValue) return keyValue
  const title = (item.title || '').toLowerCase().trim()
  if (isCompositeExecutorSource(title, text)) {
    const call = COMPOSITE_TOOL_CALL.exec(text)
    // the call may take its arguments inline or from a jobs list built before it
    if (call?.[1] === 'exec_command') return extractJsStringProperty(text, 'cmd')
    return undefined
  }
  if (NOISY_COMMAND_TITLES.has(title) && !looksLikeStructuredData(text)) return text
  return undefined
}

function isCompositeExecutorSource(title: string, text: string) {
  return title === 'exec' && /\btools\.[A-Za-z_][A-Za-z0-9_]*/.test(text)
}

// Codex code mode wraps public tool calls in a small JavaScript program and the
// activity stream records that wrapper as `exec`. The useful data is still in
// the preview (`tools.exec_command({ cmd: "bun test …" })`), so recover it
// instead of reducing every distinct action to the same "run command" label.
// The preview is capped upstream and may end halfway through a quoted value;
// extraction therefore accepts a missing closing quote and returns the honest
// visible prefix rather than falling back to generic chrome.
const COMPOSITE_TOOL_CALL = /\btools\.([A-Za-z_][A-Za-z0-9_]*)\s*\(/

function compositeExecutorAction(source: string): string {
  const nestedTool = COMPOSITE_TOOL_CALL.exec(source)?.[1]
  if (!nestedTool) return 'run tool'

  if (nestedTool === 'exec_command') return 'run command'
  if (nestedTool === 'view_image') {
    const path = extractJsStringProperty(source, 'path')
    return path ? `view image ${shortenPathish(path)}` : 'view image'
  }
  if (nestedTool === 'write_stdin') {
    const chars = extractJsStringProperty(source, 'chars')
    return chars ? 'interact with command' : 'check command'
  }
  if (nestedTool === 'apply_patch') return 'apply changes'
  return nestedTool.replace(/__/g, ' ').replace(/_/g, ' ')
}

const JS_STRING_PROPERTY_PATTERNS = new Map<string, RegExp>()
const JS_STRING_ESCAPES: Record<string, string> = { n: '\n', r: '\r', t: '\t', b: '\b', f: '\f', v: '\v' }

function extractJsStringProperty(source: string, property: string, preserveTruncation = false): string | undefined {
  let propertyPattern = JS_STRING_PROPERTY_PATTERNS.get(property)
  if (!propertyPattern) {
    propertyPattern = new RegExp(`(?:["']${property}["']|\\b${property}\\b)\\s*:\\s*(["'\`])`)
    JS_STRING_PROPERTY_PATTERNS.set(property, propertyPattern)
  }
  const match = propertyPattern.exec(source)
  if (!match || match.index == null) return undefined
  return readStringPreview(source, match.index + match[0].length, match[1]!, preserveTruncation)
}

function readStringPreview(source: string, start: number, quote: string, preserveTruncation = false): string | undefined {
  let escaped = false
  let end = start
  for (; end < source.length; end++) {
    const char = source[end]
    if (escaped) {
      escaped = false
      continue
    }
    if (char === '\\') {
      escaped = true
      continue
    }
    if (char === quote) break
  }
  const raw = end === source.length && !preserveTruncation
    ? source.slice(start).replace(/…$/, '').trimEnd()
    : source.slice(start, end)
  if (!raw) return undefined
  if (end < source.length && quote === '"') {
    try {
      return JSON.parse(`"${raw}"`)
    } catch {
    }
  }
  return raw.replace(/\\(?:u([0-9a-fA-F]{4})|x([0-9a-fA-F]{2})|([nrtbfv"'`\\$]))/g, (_, unicode, byte, char) => (
    char ? JS_STRING_ESCAPES[char] ?? char : String.fromCharCode(parseInt(unicode ?? byte, 16))
  ))
}

function parseCommandTextFromJson(text: string) {
  if (!text.startsWith('{')) return undefined
  try {
    const parsed = JSON.parse(text)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return undefined
    for (const [key, value] of Object.entries(parsed)) {
      if (!COMMAND_FIELD_NAMES.has(key.toLowerCase())) continue
      if (typeof value === 'string' && value.trim()) return value.trim()
      if (Array.isArray(value) && value.every((part) => typeof part === 'string')) {
        return value.join(' ').trim() || undefined
      }
    }
  } catch {
    // the preview is capped upstream and can end inside the command string,
    // so take its visible prefix rather than showing raw JSON.
    const command = /"(cmd|command|commandline)"\s*:\s*"/i.exec(text)
    return command ? extractJsStringProperty(text, command[1]!) : undefined
  }
  return undefined
}

function parseCondensedCommand(text: string) {
  const match = /^(cmd|command|commandline):\s*([\s\S]+)$/i.exec(text)
  return match?.[2]?.trim() || undefined
}

function looksLikeStructuredData(text: string) {
  return text.startsWith('{') || text.startsWith('[')
}

function eventTitle(kind: ChatEventKind, title: string | undefined): string {
  const clean = compactTitle(title || '')
  if (clean && !isGenericEventTitle(clean)) return clean
  switch (kind) {
    case 'tool':
      return 'tool'
    case 'file':
      return 'file changed'
    case 'state':
      return 'session activity'
    case 'control':
      return 'control'
    case 'notice':
      return 'notice'
    case 'activity':
      return 'activity'
    case 'note':
      return 'note'
  }
}

function isGenericEventTitle(title: string) {
  const clean = title.toLowerCase().trim()
  return clean === 'unknown' || clean === 'undefined' || clean === 'null'
}

type FleetRow = Extract<ChatRow, { type: 'fleet' }>

type ChatTurn = {
  input: ChatRow[]
  nextPromptId: string | undefined
  folded: boolean
  output: ChatRow[]
}

const chatTurns = new WeakMap<ChatRow, ChatTurn>()

function buildChatTurns(rows: ChatRow[], fold?: { lastTurnRunning: boolean }): ChatRow[] {
  const output: ChatRow[] = []
  const paired = new Set<string>()
  let shares: ReturnType<typeof attachmentGroupItems> | undefined
  let turn: ChatRow[] = []
  let prompt: UserRow | undefined
  const flush = (nextPromptId?: string) => {
    if (!turn.length) return
    const key = prompt ?? turn[0]!
    const folded = !!fold && (nextPromptId !== undefined || !fold.lastTurnRunning)
    const previous = chatTurns.get(key)
    if (previous && previous.nextPromptId === nextPromptId && previous.folded === folded &&
        previous.input.length === turn.length && previous.input.every((row, i) => row === turn[i])) {
      output.push(...previous.output)
    } else {
      // without folding, an earlier turn's notes move in with its steps
      const grouped = groupEventRows(turn, prompt?.id, nextPromptId, !fold && nextPromptId !== undefined)
      const finished = folded ? [] : grouped
      if (folded) foldTurn(grouped, prompt?.tsMs, finished)
      const result = fuseAdjacentAttachmentRows(finished)
      chatTurns.set(key, { input: turn, nextPromptId, folded, output: result })
      output.push(...result)
    }
    turn = []
  }
  for (const row of rows) {
    if (row.type === 'user') {
      flush(row.id)
      output.push(row)
      prompt = row
      continue
    }
    const fleet = row.type === 'eventGroup' && row.totalCount === 1 ? readFleetRow(row) : null
    if (fleet?.shareTarget !== undefined) {
      // a share may arrive in a different turn than the tool result that made it.
      shares ??= rows.flatMap((row) => row.type === 'attachment' ? attachmentGroupItems(row.group) : [])
      const share = shares.find((share) => !paired.has(share.id)
        && shareTargetName(share.path ?? share.url ?? '') === fleet.shareTarget
        && Math.abs(share.createdAtMs - row.tsMs) <= SHARE_CHIP_PAIRING_MS)
      if (share) {
        paired.add(share.id)
        continue
      }
    }
    const last = turn.at(-1)
    if (fleet && last?.type === 'fleet' && sameFleetAction(last.chips[0], fleet.row.chips[0])) {
      turn[turn.length - 1] = fleet.row
      continue
    }
    turn.push(fleet?.row ?? row)
  }
  flush()
  return deduplicateRowIds(output)
}

function deduplicateRowIds(rows: ChatRow[]): ChatRow[] {
  const seen = new Set<string>()
  let hasDuplicate = false
  for (const row of rows) {
    if (seen.has(row.id)) {
      hasDuplicate = true
      break
    }
    seen.add(row.id)
  }
  if (!hasDuplicate) return rows
  seen.clear()
  const renamedWorkIds = new Map<string, string>()
  return rows.map((row) => {
    const mappedWorkId = row.workId ? renamedWorkIds.get(row.workId) ?? row.workId : undefined
    let id = row.id
    if (seen.has(id)) {
      const hint = row.type === 'fleet' ? row.chips[0]?.item.id : undefined
      const base = hint ? `${id}:${hint}` : id
      let candidate = hint ? base : `${base}#2`
      let suffix = hint ? 2 : 3
      while (seen.has(candidate)) candidate = `${base}#${suffix++}`
      if (row.type === 'work') renamedWorkIds.set(row.id, candidate)
      id = candidate
    }
    seen.add(id)
    if (id === row.id && mappedWorkId === row.workId) return row
    if (row.type === 'fleet' && row.chips[0]?.id === row.id) {
      return {
        ...row,
        id,
        ...(mappedWorkId !== undefined && { workId: mappedWorkId }),
        chips: [{ ...row.chips[0]!, id }, ...row.chips.slice(1)],
      }
    }
    return {
      ...row,
      id,
      ...(mappedWorkId !== undefined && { workId: mappedWorkId }),
    }
  })
}

// an agent repeating the same action back to back (a retried task create, a
// resent message) is one action to the reader.
function sameFleetAction(a: FleetChip | undefined, b: FleetChip | undefined) {
  if (!a || !b || a.verb === 'helper' || a.label !== b.label || a.target !== b.target) return false
  return a.verb === 'task' || a.message === b.message
}

// a note reads among the steps it sits between and is not counted as one
function noteEventRow({ id, tsMs, seq, text }: Extract<ChatRow, { type: 'note' }>) {
  const row = eventRow({ id, tsMs, seq, kind: 'note', title: 'note', body: text }) as Extract<ChatRow, { type: 'eventGroup' }>
  return { ...row, summaryCounts: activityGroupSummaryCounts([]) }
}

function groupEventRows(rows: ChatRow[], previousRowId: string | undefined, nextPromptId: string | undefined, tuckNotes: boolean): ChatRow[] {
  const grouped: ChatRow[] = []
  let run: Extract<ChatRow, { type: 'eventGroup' }>[] = []

  const flush = (nextRowId?: string) => {
    if (!run.length) return
    const heldItems = run.flatMap((row) => row.allItems)
    if (heldItems.every((item) => item.kind === 'note')) {
      grouped.push(...heldItems.map((item): ChatRow => ({ type: 'note', id: item.id, tsMs: item.tsMs ?? 0, seq: item.seq, text: item.body ?? '' })))
      run = []
      return
    }
    const meaningfulItems = heldItems.filter((item) => item.kind !== 'state')
    const totalCount = run.reduce((count, row) => count + row.totalCount, 0)
    const allItems = meaningfulItems.length ? meaningfulItems : heldItems
    const items = tailActivityGroupPreview(allItems, totalCount)
    const summaryCounts = combineActivityGroupSummaryCounts(run.map((row) => row.summaryCounts))
    const latest = latestVisibleEvent(items)
    const afterId = `activity:after:${previousRowId ?? run[0].id}`
    const beforeId = nextRowId && `activity:before:${nextRowId}`
    grouped.push({
      type: 'eventGroup',
      // a run keys on the row before it, which neither appending activity, a
      // finished call replacing its running event, nor the reply that closes it
      // changes, so the row keeps its measured height. the first run has no
      // row before it and keys on its first event, and prepending older history
      // would change that, so once closed it keys on the row after it.
      id: previousRowId === undefined && beforeId ? beforeId : afterId,
      disclosureIds: beforeId ? [beforeId, afterId] : [afterId],
      kind: 'activity',
      tsMs: latest.tsMs ?? run[run.length - 1].tsMs,
      seq: latest.seq ?? run[run.length - 1].seq,
      items,
      allItems,
      latest,
      totalCount,
      hiddenCount: Math.max(0, totalCount - items.length),
      summaryCounts,
      ...activityGroupLabels(summaryCounts),
      anyError: run.some((row) => row.anyError),
      anyRunning: run.some((row) => row.anyRunning),
    })
    run = []
  }

  let fleet: FleetRow | undefined
  for (const row of rows) {
    if (row.type === 'eventGroup' || (tuckNotes && row.type === 'note')) {
      fleet = undefined
      run.push(row.type === 'note' ? noteEventRow(row) : row)
      continue
    }
    if (row.type === 'fleet') {
      if (fleet) {
        const chipIds = new Set(fleet.chips.map((chip) => chip.id))
        for (const chip of row.chips) {
          let id = chip.id
          if (chipIds.has(id)) {
            const base = `${chip.id}:${chip.item.id}`
            id = base
            let suffix = 2
            while (chipIds.has(id)) id = `${base}#${suffix++}`
          }
          chipIds.add(id)
          fleet.chips.push(id === chip.id ? chip : { ...chip, id })
        }
        fleet.tsMs = row.tsMs
        fleet.seq = row.seq
        continue
      }
      fleet = { ...row, chips: [...row.chips] }
      flush(fleet.id)
      grouped.push(fleet)
      previousRowId = fleet.id
      continue
    }
    fleet = undefined
    flush(row.id)
    grouped.push(row)
    previousRowId = row.id
  }
  flush(nextPromptId)
  return grouped
}

// fuse back-to-back attachments of the same side and kind after turn folding so
// file/link shares that were separated by collapsed work flow in one horizontal rail.
function fuseAdjacentAttachmentRows(rows: ChatRow[]): ChatRow[] {
  const fused: ChatRow[] = []
  for (const row of rows) {
    const previous = fused.at(-1)
    if (
      row.type === 'attachment' &&
      previous?.type === 'attachment' &&
      (previous.workId ?? null) === (row.workId ?? null) &&
      isUserAttachmentGroup(previous.group) === isUserAttachmentGroup(row.group)
    ) {
      if (row.group.type === 'gallery' && previous.group.type === 'gallery') {
        fused[fused.length - 1] = {
          ...previous,
          group: { ...previous.group, items: [...previous.group.items, ...row.group.items] },
        }
        continue
      }
      if (row.group.type !== 'gallery' && previous.group.type !== 'gallery') {
        const { id, createdAtMs } = previous.group
        fused[fused.length - 1] = {
          ...previous,
          group: {
            type: 'cards',
            id,
            createdAtMs,
            items: [...attachmentGroupItems(previous.group), ...attachmentGroupItems(row.group)],
          },
        }
        continue
      }
    }
    fused.push(row)
  }
  return fused
}

type WorkRow = Extract<ChatRow, { type: 'work' }>

// keep the reply that closed the turn visible, along with shares, questions, notices and the goal once met.
function foldTurn(turn: ChatRow[], startMs: number | undefined, out: ChatRow[]) {
  let reply = turn.length
  for (let index = turn.length - 1; index >= 0; index--) {
    if (turn[index]!.type === 'assistant') {
      reply = index
      break
    }
  }
  const folds = (row: ChatRow, index: number) =>
    index !== reply && (row.type === 'eventGroup' || row.type === 'fleet' || row.type === 'plan' || row.type === 'assistant' || row.type === 'note' || (row.type === 'notice' && row.goal === 'open'))
  const members = turn.filter(folds)
  const first = members[0]
  if (!first || members.every((row) => row.type === 'assistant' || row.type === 'note')) {
    out.push(...turn)
    return
  }
  const groups = members.filter((row): row is Extract<ChatRow, { type: 'eventGroup' }> => row.type === 'eventGroup')
  const labels = groups.length ? activityGroupLabels(combineActivityGroupSummaryCounts(groups.map((row) => row.summaryCounts))) : undefined
  const endMs = (turn[reply] ?? members[members.length - 1]!).tsMs
  const work: WorkRow = {
    type: 'work',
    id: `work:${first.id}`,
    tsMs: first.tsMs,
    seq: first.seq,
    label: workedForLabel(endMs - (startMs !== undefined && isVisibleTimestamp(startMs) ? startMs : first.tsMs)),
    summary: labels ? [labels.summary, labels.failure].filter(Boolean).join(' ') : '',
  }
  // the whole log opens under its row, so calls made after the reply still read before it
  turn.forEach((row, index) => {
    if (row === first) out.push(work, ...members.map((member) => ({ ...member, workId: work.id })))
    else if (!folds(row, index)) out.push(row)
  })
}

export function workedForLabel(durationMs: number): string {
  const seconds = Math.round(durationMs / 1000)
  if (!Number.isFinite(seconds) || seconds < 1) return 'Worked'
  if (seconds < 60) return `Worked for ${seconds}s`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `Worked for ${minutes}m ${seconds % 60}s`
  return `Worked for ${Math.floor(minutes / 60)}h ${minutes % 60}m`
}

const SHARE_CHIP_PAIRING_MS = 5 * 60_000

type FleetCall = { row: FleetRow; shareTarget?: string }
const fleetRows = new WeakMap<ChatRow, FleetCall | null>()

function readFleetRow(row: Extract<ChatRow, { type: 'eventGroup' }>): FleetCall | null {
  const cached = fleetRows.get(row)
  if (cached !== undefined) return cached
  const result = fleetRow(row)
  fleetRows.set(row, result)
  return result
}

function fleetRow(row: Extract<ChatRow, { type: 'eventGroup' }>): FleetCall | null {
  const item = row.items[0]
  if (!item) return null
  const command = formatCommandText(item) ?? item.body?.trim() ?? ''
  const helper = item.title === 'Agent' ? parseHelper(item.body) : undefined
  const parsed = helper ?? parseFleetCommand(command)
  if (!parsed) return null
  const shareStatusLabel = parsed.verb === 'share'
    ? row.anyError ? 'Share failed' : row.anyRunning ? 'Sharing' : undefined
    : undefined
  // the terminal event and the stored fleet group both belong to the original call
  const first = row.toolStartSeq ?? item.seq
  const id = first === undefined ? `fleet:${row.id}` : `fleet:seq:${first}`
  const chip: FleetChip = {
    id,
    label: shareStatusLabel ?? parsed.label,
    verb: parsed.verb,
    target: shareStatusLabel ? undefined : parsed.target,
    taskId: parsed.taskId,
    modelHint: parsed.modelHint,
    message: parsed.message,
    command: helper ? helper.prompt ?? '' : command,
    item,
    running: row.anyRunning,
    error: row.anyError,
  }
  return {
    row: { type: 'fleet', id, tsMs: row.tsMs, seq: row.seq, chips: [chip] },
    shareTarget: parsed.shareTarget && !row.anyRunning && !row.anyError && item.status === 'done'
      ? shareTargetName(parsed.shareTarget) : undefined,
  }
}

const SHARE_SUBCOMMANDS = new Set(['get', 'list', 'open', 'show', 'help'])

const FLEET_VALUE_FLAGS = new Set([
  '-s', '--slug', '--title', '-m', '--message', '--cwd', '--agent', '--runner', '-e', '--effort', '--account',
  '--account-strategy', '--account-pool', '--machine', '-p', '--prompt', '--timeout', '--wait-timeout',
  '--parent', '--parent-id', '-w', '--worktree', '--kind', '--to', '--from', '--body',
  '--question', '--option', '--thread', '--session', '--reason', '--attach',
  '--group', '--who', '--model', '--execution-target', '--tier-authority', '--account-authority',
  '--handoff', '--task', '--brief', '--pool', '--window', '--cores', '--max', '--prepare', '--param',
  '--permissions', '--compact-at', '--avoid', '--need', '--role', '--label', '--note', '--priority', '--status', '--source',
  '--board', '--build', '--digest', '--owner-status', '--commit', '--limit', '--blocked-by',
  '--exec', '--reply', '--pid', '--process-exit', '--cancel', '--transfer', '--open', '--done', '--wall-timeout',
])

const RUN_SHELL_FLAGS = new Set(['--window', '--pool', '--wait', '--wait-timeout', '--cores', '--max', '--prepare', '--kind'])

// a helper the agent started inside its own harness. a long prompt is cut short
// in storage, so each field is read without parsing the whole of them.
function parseHelper(args: string | undefined): ParsedFleetCommand & { prompt?: string } {
  const field = (key: string) => {
    const text = new RegExp(`"${key}":"((?:[^"\\\\]|\\\\(?:["\\\\/bfnrt]|u[0-9a-f]{4}))*)`).exec(args ?? '')?.[1]
    return (text && (JSON.parse(`"${text}"`) as string).trim()) || undefined
  }
  return { label: 'Helper', verb: 'helper', target: field('description'), prompt: field('prompt') }
}

type ParsedFleetCommand = {
  label: string
  verb?: FleetCommandVerb
  target?: string
  taskId?: string
  modelHint?: string
  message?: string
  shareTarget?: string
}

const TASK_ID_RE = /^t-[a-z0-9]{4,}-[a-z0-9]{2,}$/

export function isRawTaskId(value: string | undefined): boolean {
  const clean = value?.trim()
  return Boolean(clean && TASK_ID_RE.test(clean))
}

function asTaskId(value: string | undefined): string | undefined {
  const clean = value?.trim()
  return clean && TASK_ID_RE.test(clean) ? clean : undefined
}

function cleanFleetMessage(raw: string | undefined): string | undefined {
  const trimmed = raw?.trim()
  return trimmed ? trimmed : undefined
}

function shareFallbackTitle(rawPath: string | undefined): string | undefined {
  const clean = rawPath?.trim().replace(/\/+$/, '')
  if (!clean || clean.startsWith('-')) return undefined
  const base = clean.split('/').pop()?.trim()
  return base || undefined
}

function parseFleetModelHint(flags: ReadonlyMap<string, string>): string | undefined {
  const who = fleetTarget(flags.get('--who'))
  if (who) return who.replace(/^(?:model|agent|group):/i, '')
  return fleetTarget(flags.get('--model') ?? flags.get('-m'))
    ?? fleetTarget(flags.get('--agent'))
    ?? fleetTarget(flags.get('--group'))
    ?? fleetTarget(flags.get('--runner'))
}

function isTruncatedToken(value: string | undefined): boolean {
  return Boolean(value && value.endsWith('…'))
}

function splitShellSegments(shell: string): string[] {
  const segments: string[] = []
  let start = 0
  let quote: '"' | "'" | undefined
  for (let i = 0; i < shell.length; i++) {
    const ch = shell[i]!
    if (quote) {
      if (ch === '\\' && quote === '"') {
        i++
        continue
      }
      if (ch === quote) quote = undefined
      continue
    }
    if (ch === '"' || ch === "'") {
      quote = ch
      continue
    }
    if ((ch === '&' && shell[i + 1] === '&') || (ch === '|' && shell[i + 1] === '|')) {
      segments.push(shell.slice(start, i))
      i++
      start = i + 1
      continue
    }
    if (ch === ';' || ch === '|' || ch === '\n' || ch === '(') {
      segments.push(shell.slice(start, i))
      start = i + 1
    }
  }
  segments.push(shell.slice(start))
  return segments
}

function parseFleetCommand(command: string): ParsedFleetCommand | undefined {
  // code-mode calls wrap the shell command in js: exec_command({cmd:"tm send ..."})
  const shell = command.replace(/\b(?:cmd|command)"?\s*:\s*"/g, '\n')
  for (const segment of splitShellSegments(shell)) {
    const words = shellWords(segment)
    let index = 0
    while (index < words.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(words[index]!)) index++
    if (words[index] !== 'tm') continue
    let verb = words[index + 1]
    let args = words.slice(index + 2)
    if (verb === 'session' && (args[0] === 'respawn' || args[0] === 'handoff')) {
      verb = args[0]
      args = args.slice(1)
    }
    const flags = new Map<string, string>()
    const positional: string[] = []
    let hasDoubleDash = false
    for (let i = 0; i < args.length; i++) {
      const word = args[i]!
      if (word === '--') {
        hasDoubleDash = true
        break
      }
      if (word.startsWith('-')) {
        const eq = word.indexOf('=')
        if (eq > 0) flags.set(word.slice(0, eq), word.slice(eq + 1))
        else if (FLEET_VALUE_FLAGS.has(word)) flags.set(word, args[++i] ?? '')
        else flags.set(word, '')
        continue
      }
      // shell redirections are not arguments: `2>&1`, `>/dev/null`, `> out.log`
      if (/^\d*[<>]/.test(word)) {
        if (/^\d*[<>]+&?$/.test(word)) i++
        continue
      }
      positional.push(word)
    }
    const target = fleetTarget(positional[0])
    const modelHint = parseFleetModelHint(flags)
    switch (verb) {
      case 'send': {
        const message = cleanFleetMessage(flags.get('-m') ?? flags.get('--message') ?? positional.slice(1).join(' '))
        return { verb, target, message, label: target ? `Messaged ${target}` : 'Sent a message' }
      }
      case 'run': {
        if (positional[0] === 'land') {
          if (positional.slice(1).includes('dry_run=true') || flags.has('--help') || flags.has('-h')) continue
          return { verb, target: undefined, label: 'Queued landing' }
        }
        if (
          positional[0] === 'local'
          || positional[0] === 'sh'
          || isTruncatedToken(positional[0])
          || flags.has('--help')
          || flags.has('-h')
          || flags.has('--dry-run')
        ) {
          continue
        }
        const slug = fleetTarget(flags.get('--slug') ?? flags.get('-s'))
        const hasShellJobFlag = hasDoubleDash || [...RUN_SHELL_FLAGS].some((flag) => flags.has(flag))
        const hasAgentSelector = Boolean(slug || modelHint || flags.has('--task'))
        if (hasShellJobFlag && !hasAgentSelector) continue
        const message = cleanFleetMessage(flags.get('--prompt') ?? flags.get('-p') ?? flags.get('--brief'))
        const hasCompleteRunnerTarget = Boolean(
          positional[0]
          && !isTruncatedToken(positional[0])
          && !/^[./~]/.test(positional[0]),
        )
        // never label truncated or shell-routed `tm run` calls (e.g. `tm run lo…`, `tm run --m…`) as starting an agent
        if (!hasAgentSelector && !message && !hasCompleteRunnerTarget) continue
        return { verb, target: slug, modelHint, message, label: slug ? `Started ${slug}` : 'Started an agent' }
      }
      case 'share': {
        const question = flags.get('--question')
        const message = cleanFleetMessage(flags.get('-m') ?? flags.get('--message') ?? question)
        if (question !== undefined) {
          const title = fleetTarget(flags.get('--title')) ?? shareFallbackTitle(positional[0])
          return { verb, target: title, message, label: title ? `Asked you ${title}` : 'Asked you' }
        }
        if (!positional[0] || SHARE_SUBCOMMANDS.has(positional[0]) || flags.has('--help') || flags.has('-h') || flags.has('--watch')) return undefined
        const title = fleetTarget(flags.get('--title')) ?? fleetTarget(positional[0] && shareTargetName(positional[0])) ?? shareFallbackTitle(positional[0])
        return {
          verb,
          target: title,
          message,
          label: title ? `Shared ${title}` : 'Shared',
          shareTarget: flags.has('--session') ? undefined : positional[0],
        }
      }
      case 'handoff': {
        const message = cleanFleetMessage(flags.get('-m') ?? flags.get('--message') ?? flags.get('--handoff'))
        return { verb, target, modelHint, message, label: target ? `Handed off to ${target}` : 'Handed off' }
      }
      case 'respawn': {
        const message = cleanFleetMessage(flags.get('--handoff') ?? flags.get('-m') ?? flags.get('--message'))
        return { verb, target, modelHint, message, label: target ? `Respawned ${target}` : 'Respawned' }
      }
      case 'stop': {
        const message = cleanFleetMessage(flags.get('--reason') ?? flags.get('-m') ?? flags.get('--message'))
        return { verb, target, message, label: target ? `Stopped ${target}` : 'Stopped' }
      }
      case 'finish': {
        const message = cleanFleetMessage(flags.get('--handoff') ?? flags.get('-m') ?? flags.get('--message'))
        return { verb, message, label: 'Finished' }
      }
      case 'ask': {
        const message = cleanFleetMessage(flags.get('-m') ?? flags.get('--message') ?? positional.slice(1).join(' '))
        return { verb, target, message, label: target ? `Asked ${target}` : 'Asked' }
      }
      case 'alert': {
        const message = cleanFleetMessage(flags.get('-m') ?? flags.get('--message') ?? positional.join(' '))
        return { verb, message, label: 'Sent an alert' }
      }
      case 'update': {
        const message = cleanFleetMessage(flags.get('-m') ?? flags.get('--message') ?? flags.get('--note'))
        return { verb, message, label: 'Updated' }
      }
      case 'task': {
        if (flags.has('--help') || flags.has('-h')) continue
        const sub = positional[0]
        if (sub === 'create') {
          const title = fleetTarget(positional[1])
          const parentId = asTaskId(flags.get('--parent') ?? flags.get('--parent-id'))
          const message = cleanFleetMessage(flags.get('--body') ?? flags.get('--note') ?? flags.get('-m'))
          return { verb, target: title, taskId: parentId, message, label: title ? `Created task ${title}` : 'Created task' }
        }
        if (sub === 'update') {
          const taskId = fleetTarget(positional[1])
          const status = flags.get('--status')?.trim().replaceAll('_', ' ')
          const note = cleanFleetMessage(flags.get('--note') ?? flags.get('--body'))
          const label = status && !note
            ? (taskId ? `Marked ${taskId} ${status}` : `Marked task ${status}`)
            : (taskId ? `Updated task ${taskId}` : 'Updated task')
          return { verb, target: taskId, taskId: asTaskId(taskId), message: note, label }
        }
        if (sub === 'slots') {
          const lane = fleetTarget(positional[1])
          return { verb, target: lane, taskId: asTaskId(lane), modelHint, label: lane ? `Updated slots ${lane}` : 'Updated slots' }
        }
        if (sub === 'link') {
          const taskId = fleetTarget(positional[1])
          return { verb, target: taskId, taskId: asTaskId(taskId), label: taskId ? `Linked task ${taskId}` : 'Linked task' }
        }
        continue
      }
      case 'wait': {
        const isArming = flags.has('--exec')
          || flags.has('--reply')
          || flags.has('--task')
          || flags.has('--board')
          || flags.has('--pid')
          || flags.has('--process-exit')
        if (!isArming || flags.has('--help') || flags.has('-h') || flags.has('--list') || flags.has('--cancel') || flags.has('--open')) continue
        const waitTaskId = asTaskId(flags.get('--task') ?? flags.get('--board'))
        const waitTarget = fleetTarget(
          flags.get('--label')
          ?? flags.get('--board')
          ?? flags.get('--reply')
          ?? flags.get('--task')
          ?? flags.get('--pid')
          ?? flags.get('--process-exit'),
        )
        return { verb, target: waitTarget, taskId: waitTaskId, label: waitTarget ? `Waiting on ${waitTarget}` : 'Armed wait' }
      }
      case 'git': {
        const sub = positional[0]
        if (sub === 'worktree') {
          const action = positional[1]
          if (action !== 'add' && action !== 'remove') continue
          const slug = fleetTarget(positional[2])
          const prefix = action === 'remove' ? 'Removed worktree' : 'Created worktree'
          return { verb, target: slug, label: slug ? `${prefix} ${slug}` : prefix }
        }
        continue
      }
    }
  }
  return undefined
}

// mirrors fleet_command_verb in src/projection.rs, which splits these into their own rows
export function fleetCommandLabel(command: string): string | undefined {
  return parseFleetCommand(command)?.label
}

// a share target by its last path segment, which is how a path typed as
// relative, ~ or $var still matches the absolute path the share records.
function shareTargetName(target: string): string {
  const trimmed = target.trim().replace(/[?#].*$/, '').replace(/\/+$/, '')
  return /^\d+$/.test(trimmed) ? `localhost:${trimmed}` : trimmed.split('/').pop() ?? trimmed
}

function fleetTarget(word: string | undefined): string | undefined {
  const clean = word?.trim().replace(/\)+$/, '')
  if (!clean || clean.startsWith('$')) return undefined
  return clean.length > 40 ? `${clean.slice(0, 39)}…` : clean
}

function shellWords(text: string): string[] {
  const words: string[] = []
  for (const match of text.matchAll(/"((?:\\.|[^"\\])*)"?|'([^']*)'?|(\S+)/g)) {
    words.push(match[1] ?? match[2] ?? match[3] ?? '')
  }
  return words
}

function latestVisibleEvent(items: ChatEventItem[]) {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]
    if (item && item.kind !== 'state') return item
  }
  return items[items.length - 1]
}

function insertTimeSeparators(rows: ChatRow[], omitLeading = false): ChatRow[] {
  let lastMarkerTs: number | undefined
  return rows.map((row) => {
    const tsMs = row.tsMs
    // a folded row is usually hidden, so the day turn lands on the next row shown
    if (row.workId || !isVisibleTimestamp(tsMs) || !shouldInsertTimeSeparator(tsMs, lastMarkerTs)) return row
    const leading = lastMarkerTs === undefined
    lastMarkerTs = tsMs
    // while older pages remain unloaded above, row 0 is not the start of its day;
    // omitting a temporary leading label avoids shrinking the anchor row on every load-more.
    if (leading && omitLeading) return row
    return { ...row, daySeparator: tsMs }
  })
}

function shouldInsertTimeSeparator(tsMs: number, lastMarkerTs: number | undefined) {
  if (!lastMarkerTs) return true
  // day turns only. every visible message already prints its own time, so a
  // fifteen-minute gap marker was pure noise between them.
  return !sameDay(tsMs, lastMarkerTs)
}

function isVisibleTimestamp(tsMs: number | undefined): tsMs is number {
  return typeof tsMs === 'number' && Number.isFinite(tsMs) && tsMs >= MIN_VISIBLE_TIMESTAMP_MS
}

function compactText(text: string, max: number): string {
  if (text.length <= max) return text
  return `${text.slice(0, Math.max(0, max - TRUNCATED_TEXT_SUFFIX.length)).trimEnd()}${TRUNCATED_TEXT_SUFFIX}`
}

function compactTitle(text: string): string {
  return compactText(text.replace(/\s+/g, ' ').trim(), 96)
}

function activityOrder(item: ActivityItem) {
  return item.seq ?? item.tsMs ?? 0
}

function isErrorStatus(status: string | undefined) {
  return status === 'error' || status === 'failed' || status === 'output-error'
}

export function isRunningStatus(status: string | undefined) {
  return status === 'running' || status === 'sending' || status === 'queued' || status === 'input-streaming' || status === 'input-available'
}

function endedEventStatus(status: string | undefined) {
  return isRunningStatus(status) || /^(running|pending|started|in_progress)$/i.test(status ?? '')
    ? 'interrupted'
    : status
}

let cachedDayStart = NaN
let cachedDayEnd = NaN

function sameDay(a: number, b: number) {
  if (a >= cachedDayStart && a < cachedDayEnd) {
    return b >= cachedDayStart && b < cachedDayEnd
  }
  const da = new Date(a)
  const start = new Date(da.getFullYear(), da.getMonth(), da.getDate()).getTime()
  const end = new Date(da.getFullYear(), da.getMonth(), da.getDate() + 1).getTime()
  cachedDayStart = start
  cachedDayEnd = end
  return b >= start && b < end
}

const SHORT_MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const

export function formatTimeSeparator(tsMs: number) {
  const date = new Date(tsMs)
  const month = SHORT_MONTHS[date.getMonth()]
  const day = date.getDate()
  const year = date.getFullYear()
  const sameYear = year === new Date(nowMs()).getFullYear()
  const hours24 = date.getHours()
  const hours12 = hours24 % 12 || 12
  const minutes = String(date.getMinutes()).padStart(2, '0')
  const ampm = hours24 < 12 ? 'AM' : 'PM'
  return `${month} ${day}${sameYear ? '' : `, ${year}`}, ${hours12}:${minutes} ${ampm}`
}

export function rowDisclosureIds(row: ChatRow): string[] {
  return row.type === 'eventGroup' && row.disclosureIds ? row.disclosureIds : [row.id]
}

// opened only grows once rows newer than the open arrive: a group's timestamp
// follows its latest call and can move either way while calls stream, so it
// decides once and never closes a group.
export type FeedEntry = {
  sessionId: string
  after: number
  trailing: ChatRow | undefined
  opened: Set<string>
  newest: number
  live: boolean
  settled: boolean
}

export function nextFeedEntry({
  entry,
  sessionId,
  timelineRows,
  pendingRows,
  trailingGroup,
  liveSlotTsMs,
  loaded,
  now,
}: {
  entry: FeedEntry | undefined
  sessionId: string
  timelineRows: readonly ChatRow[]
  pendingRows: readonly ChatRow[]
  trailingGroup: ChatRow | undefined
  liveSlotTsMs: number | undefined
  loaded: boolean
  now: number
}): FeedEntry | undefined {
  if (timelineRows.length === 0) return entry
  const newest = timelineRows.reduce((latest, row) => Math.max(latest, row.tsMs), 0)
  const same = entry?.sessionId === sessionId
  const hydrating = same && !entry.settled
  if (
    !same ||
    (hydrating && (loaded || entry.trailing !== trailingGroup || newest !== entry.newest)) ||
    (entry.settled && entry.trailing !== trailingGroup && !timelineRows.some((row) => row.tsMs > entry.after))
  ) {
    return {
      sessionId,
      after: same && !hydrating ? entry.after : now,
      trailing: trailingGroup,
      opened: new Set(trailingGroup ? rowDisclosureIds(trailingGroup) : []),
      newest,
      live: same && !hydrating && entry.live,
      settled: loaded,
    }
  }
  if (entry.settled && (newest > entry.newest || (!entry.live && (
    (liveSlotTsMs ?? 0) > entry.after || pendingRows.some((row) => row.tsMs > entry.after)
  )))) {
    // a batch carrying any row written before the open is the catch-up landing,
    // even when a live stream or a row written since arrived first or rides in with it.
    const hasCatchup = newest > entry.newest &&
      timelineRows.some((row) => row.tsMs > entry.newest && row.tsMs <= entry.after)
    const live = hasCatchup
      ? false
      : entry.live || (liveSlotTsMs ?? 0) > entry.after ||
        pendingRows.some((row) => row.tsMs > entry.after) ||
        newest > entry.newest
    return { ...entry, newest: Math.max(newest, entry.newest), live }
  }
  return entry
}

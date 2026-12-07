import { sidecar, type SidecarContext, type TranscriptItem } from 'team-machine'

// opt in through schedules/session-notes.ts. runner= and account= select a
// summary model and login. otherwise use the chat's provider and login.
// --dry records usage in the schedule log without publishing summaries.

const MIN_NEW_MESSAGES = 4
const MIN_SUMMARY_GAP_MS = 10 * 60_000
// about 6k tokens of new transcript per call; older text is dropped first
const MAX_INPUT_CHARS = 24_000
const TOOL_LINE_CHARS = 160

interface Notes {
  cursor?: number
  lastSummaryMs?: number
  lastSummary?: Summary
}

interface Summary {
  headline: string
  body: string
  topics: string[]
}

const SUMMARY_INSTRUCTIONS = `You keep a running summary of one coding agent's session for the person who manages many such sessions. You get the summary so far, if any, and the newest piece of the session's transcript: user and agent messages, plus one line per tool call. Reply with JSON only:
{"headline": "<what the session is working on, under 12 words>", "body": "<2 to 5 short plain sentences: current state, what changed in this piece, anything blocked or waiting on a person>", "topics": ["<up to 3 of: mobile desktop web data infra design auth terminal perf refactor test docs release build>"]}
Write plainly. Name files, commands and results when they matter. Never invent progress the transcript does not show.`

const isMessage = (item: TranscriptItem) =>
  item.kind === 'activity.user_message' || item.kind === 'activity.assistant_message' || item.kind === 'send' || item.kind === 'answer'

function line(item: TranscriptItem): string | undefined {
  const payload = item.payload as Record<string, any>
  switch (item.kind) {
    case 'activity.user_message':
      return `USER: ${payload.text}`
    case 'activity.assistant_message':
      return `AGENT: ${payload.text}`
    case 'send':
    case 'answer':
      return `SENT TO AGENT: ${payload.text}`
    case 'activity.tool_call':
      return `TOOL ${payload.tool}: ${String(payload.args_preview ?? '').slice(0, TOOL_LINE_CHARS)}`
    case 'activity.question':
      return `AGENT ASKED: ${payload.prompt}`
  }
}

function render(items: TranscriptItem[], maxChars: number): string {
  const lines = items.map(line).filter((text): text is string => !!text?.trim())
  let text = lines.join('\n')
  if (text.length > maxChars) text = `[earlier transcript omitted]\n${text.slice(-maxChars)}`
  return text
}

function parseJson<T>(text: string): T | undefined {
  const start = text.indexOf('{')
  const end = text.lastIndexOf('}')
  if (start < 0 || end <= start) return
  try {
    return JSON.parse(text.slice(start, end + 1)) as T
  } catch {
    return
  }
}

function record(ctx: SidecarContext<Notes>, entry: Record<string, unknown>) {
  console.log(JSON.stringify({ sidecar: 'session-notes', ts_ms: Date.now(), session: ctx.session.id, ...entry }))
}

async function writeSummary(ctx: SidecarContext<Notes>, final: boolean) {
  const state = ctx.state
  if (!final && state.lastSummaryMs && Date.now() - state.lastSummaryMs < MIN_SUMMARY_GAP_MS) return
  const { items, through } = await ctx.transcript.since(state.cursor ?? 0)
  const messages = items.filter(isMessage).length
  if (messages === 0 || (!final && messages < MIN_NEW_MESSAGES)) return
  const dry = ctx.args.includes('--dry')
  const option = (name: string) => ctx.args.find((arg) => arg.startsWith(`${name}=`))?.slice(name.length + 1)
  const selectedRunner = option('runner')
  const runner = selectedRunner ?? ctx.session.runner ?? ctx.session.harness
  if (!runner) return
  const account = option('account') ?? (selectedRunner ? undefined : ctx.session.launch_account?.name ?? undefined)
  const transcript = render(items, MAX_INPUT_CHARS)
  // each call starts fresh from the last summary: summaries land 10+ minutes
  // apart, past the provider's prompt cache, so a continued conversation
  // resent its history mostly uncached (measured 2026-12-01)
  const previous = state.lastSummary ? `Summary so far: ${JSON.stringify(state.lastSummary)}\n\n` : ''
  state.lastSummaryMs = Date.now()
  const reply = await ctx.model.respond({ runner, account, instructions: SUMMARY_INSTRUCTIONS, input: `${previous}Transcript:\n${transcript}` })
  const summary = parseJson<Summary>(reply.text)
  record(ctx, {
    kind: 'summary',
    dry,
    final,
    messages,
    input_chars: transcript.length,
    events: through - (state.cursor ?? 0),
    usage: reply.usage,
    account: reply.account,
    parsed: !!summary?.headline,
  })
  state.cursor = through
  if (!summary?.headline) return
  state.lastSummary = { headline: summary.headline, body: String(summary.body ?? '').slice(0, 2_000), topics: summary.topics ?? [] }
  if (!dry) await ctx.write({ summary: state.lastSummary, through_seq: through })
}

export default sidecar<Notes>({
  events: ['turn.ended', 'session.finished'],
  match: (session) => session.local && session.kind === 'worker' && !session.sidecars_off,
  onEvent: (ctx) => writeSummary(ctx, ctx.event.event === 'session.finished'),
})

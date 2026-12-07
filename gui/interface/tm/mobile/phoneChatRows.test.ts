import { readFileSync, writeFileSync } from 'node:fs'
import { buildSessionChatSegments, formatTimeSeparator, type ChatRow } from './sessionFeedModel'
import { PHONE_CHAT_ACTIVITY } from './phoneChatFixture'

// the reference started at 49163f37d6 and includes the restored launch sender
// and brief text. desktop changes must preserve these phone rows.
if (process.env.ONE_PLATFORM !== 'ios') throw new Error('Run with ONE_PLATFORM=ios')

const expectedFile = new URL('./phoneChatRows.expected.json', import.meta.url)

function sender(row: Extract<ChatRow, { type: 'user' }>) {
  const value = row.sender
  if (!value) return null
  return [value.kind, 'actor_kind' in value ? value.actor_kind : undefined, 'id' in value ? value.id : undefined]
    .filter(Boolean)
    .join(':')
}

function project(row: ChatRow) {
  const base = {
    type: row.type,
    id: row.id,
    ...(row.daySeparator !== undefined ? { dayLabel: formatTimeSeparator(row.daySeparator) } : {}),
  }
  switch (row.type) {
    case 'user':
      return { ...base, sender: sender(row), status: row.status ?? null, text: row.text }
    case 'eventGroup':
      return {
        ...base,
        kind: row.kind,
        items: row.items.map((item) => `${item.id} ${item.kind} ${item.status ?? ''}`.trim()),
        disclosureIds: row.disclosureIds ?? null,
        totalCount: row.totalCount,
        hiddenCount: row.hiddenCount,
        anyRunning: row.anyRunning,
        anyError: row.anyError,
      }
    case 'notice':
      return { ...base, text: row.text }
    case 'assistant':
      return { ...base, text: row.text }
    default:
      return base
  }
}

const actual: Record<string, unknown> = {}
for (const live of [true, false]) {
  const { timelineRows, pendingRows } = buildSessionChatSegments(PHONE_CHAT_ACTIVITY, false, live)
  actual[live ? 'live' : 'ended'] = { timeline: timelineRows.map(project), pending: pendingRows.map(project) }
}
const output = `${JSON.stringify(actual, null, 1)}\n`

if (process.argv.includes('--write')) {
  writeFileSync(expectedFile, output)
  console.log(`wrote ${expectedFile.pathname}`)
} else {
  const expected = readFileSync(expectedFile, 'utf8')
  if (output !== expected) {
    const was = expected.split('\n')
    const now = output.split('\n')
    const line = now.findIndex((text, index) => text !== was[index])
    console.error(`PHONE_CHAT_ROWS_FAIL the phone's chat rows changed at line ${line + 1}`)
    console.error(`  was: ${was[line]}\n  now: ${now[line]}`)
    console.error('  a web or Mac change must keep the phone value behind the platform check')
    process.exit(1)
  }
  console.log('PHONE_CHAT_ROWS_PASS')
}

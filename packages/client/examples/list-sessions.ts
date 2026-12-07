import { createTeamMachine } from '@teammachine/client'

const client = createTeamMachine({
  baseUrl: process.env.TM_DAEMON_URL ?? 'http://127.0.0.1:7777',
  token: process.env.TM_DAEMON_TOKEN,
})

for (const { record, live } of await client.sessions.list()) {
  console.log(record.id, record.slug ?? record.title ?? '', live ? 'live' : 'exited')
}

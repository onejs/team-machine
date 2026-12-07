import { createTeamMachine } from '@teammachine/client'

const [session, task] = process.argv.slice(2)
if (!session || !task) throw new Error('Usage: task-and-message.ts <session-id> <task-id>')

const client = createTeamMachine({
  baseUrl: process.env.TM_DAEMON_URL ?? 'http://127.0.0.1:7777',
  token: process.env.TM_DAEMON_TOKEN,
})

const wait = await client.wait.task(task, {
  cwd: process.env.TM_TASK_CWD ?? process.cwd(),
  timeout_seconds: 20,
})
if (wait.timed_out) {
  console.log(`Task ${task} is still ${wait.status}`)
} else {
  const delivery = await client.sessions.send(session, { text: `Task ${task} is ${wait.status}.` })
  console.log(delivery)
}

# @teammachine/client

A typed Fetch client for the Team Machine daemon. It runs in Node.js 20+ and Bun.

To try a local build, run `bun install` and `npm pack` in this directory, then install the resulting archive in your project.

```ts
import { createTeamMachine } from '@teammachine/client'

const tm = createTeamMachine({
  baseUrl: 'http://127.0.0.1:7777',
  token: process.env.TM_DAEMON_TOKEN,
})

const sessions = await tm.sessions.list()
console.log(sessions.map(({ record }) => record.id))
```

Pass the daemon bearer when the daemon requires one. The bearer authenticates
a configured daemon service principal. To act as a wrapped session, also pass
`actor: { id, token }` with that session's actor credentials. The daemon
enforces the scopes and actions attached to the principal.

- `sessions.list`, `show`, `send`, and `answer` read and control sessions.
  Inspect the send receipt for queued, refused, and delivered outcomes. Answer
  option indices are zero-based.
- `share.list` returns the share catalog. `share.url` posts a reachable
  HTTP(S) link to a session owned by the connected daemon.
- `inbox.list` reads inbox threads and `inbox.answer` settles an inbox
  question on that daemon.
- `tasks.list`, `show`, `create`, and `update` work with the daemon's task
  lanes. Pass a daemon-side `cwd` to `tasks.show` and `wait.task` to select the
  caller's task lane.
- `wait.task` waits up to 30 seconds for a task to become blocked, done, or
  canceled. `wait.open` checks whether a session has an open wait and reports
  whether its owner's store answered.

All calls accept an optional `AbortSignal` as their last argument. HTTP errors
throw `TeamMachineError` with the response status and body. The TypeScript
`paths` and `components` types also describe the wider daemon API.

After changing the daemon schema, run `bun run generate` in `packages/client`.
It reads the schema from an isolated daemon. Pass the absolute path to a built
`tm` binary to skip the debug build. See [examples](examples/) for runnable scripts.

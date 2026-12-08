---
title: Use Team Machine from TypeScript
description: Install the typed daemon client and use sessions, tasks, shares and the inbox from a script.
order: 9
---

`@teammachine/client` runs on Node.js 20+ and Bun. It needs a running Team Machine daemon of the same version. See [Install Team Machine](/getting-started/install).

## Install from a checkout

Build a package archive from the Team Machine checkout:

```sh
cd packages/client
bun install --frozen-lockfile
npm pack
```

Then install the resulting `teammachine-client-*.tgz` in your project with `npm install /path/to/archive.tgz`. The package includes TypeScript declarations and two runnable examples.

## Connect and list sessions

On the daemon host, put the daemon bearer token in your script's environment:

```sh
export TM_DAEMON_TOKEN="$(cat "${TM_HOME:-$HOME/.team-machine}/serve-token")"
```

```ts
import { createTeamMachine } from '@teammachine/client'

const tm = createTeamMachine({
  baseUrl: 'http://127.0.0.1:7777',
  token: process.env.TM_DAEMON_TOKEN,
})

for (const { record, live } of await tm.sessions.list()) {
  console.log(record.id, record.slug, live)
}
```

Change `baseUrl` if your daemon listens elsewhere. To make requests as a wrapped session, also pass `actor: { id, token }` using that session's `TM_SESSION` and `TM_TOKEN`. The daemon then checks that session's grants on each call.

A bearer token without session credentials runs as the `daemon-client@<machine-id>` service principal. If a call returns HTTP 403, check that principal's permission set. In a new configuration, this one allows listing sessions:

```ts
// fleet.ts in ~/.team-machine/config
export default defineFleet({
  permissions: {
    'sdk-read': { grants: [{ action: 'fleet.observe', scope: 'network' }] },
  },
})
```

```yaml
# config/principals/daemon-client.yaml under TM_HOME
schema: 1
kind: service
subject: daemon-client@<machine-id>
permissions: global:sdk-read
```

Get the machine ID from `tm machine show --json`. If the principal already exists, add the grant there instead. Run `tm context check` after editing.

## Send a message when a task settles

Pass a working directory on the daemon host so the daemon can find the task's lane. The wait returns when the task is blocked, done or canceled, or when the timeout expires.

```ts
const wait = await tm.wait.task(taskId, {
  cwd: '/path/on/daemon/to/project',
  timeout_seconds: 20,
})

if (!wait.timed_out) {
  const delivery = await tm.sessions.send(sessionId, {
    text: `Task ${taskId} is ${wait.status}.`,
  })
  console.log(delivery.status)
}
```

The delivery receipt says whether the message was delivered, queued or refused. `sessions.answer` accepts answer text, an exact option label or a zero-based option index. `inbox.answer` answers a question in the inbox.

`share.url` posts an HTTP(S) link from a session on the daemon, and `share.list` returns its share catalogue. `tasks.show` with a daemon-side `cwd` returns a task's body and blockers.

Each method takes an optional `AbortSignal` as its last argument. HTTP failures throw `TeamMachineError` with the status and response body.

After changing the daemon schema, regenerate the declarations from a rebuilt binary:

```sh
cd packages/client
bun run generate /absolute/path/to/tm
```

See the [HTTP API](/reference/http-api) reference.

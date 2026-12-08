---
title: Write a sidecar
description: Run a TypeScript script alongside every session to title, summarise or watch it.
order: 55
---

A sidecar is a TypeScript script that runs alongside your sessions and reacts to their events. It can title a session, keep a short summary of what an agent is doing, or watch for anything else you care about. You choose when it acts, which model it uses and what it writes. Team Machine delivers the session events and a few small primitives. Nothing runs until you enable a sidecar.

## How it runs

A sidecar is a schedule with `always: true` ([your tree](/concepts/the-tree)), which runs as one long-lived Bun process per machine and receives every local session's event. The `sidecar()` helper from `team-machine` splits those events by session, so your handler sees one session at a time:

- Events for the same session arrive in order, one at a time.
- A burst of the same event while your handler is busy collapses into one more call.
- At most two handlers run at once across sessions, unless you set `concurrency`.
- Set `events` to the ones your handler uses and the rest are dropped before any work. A busy machine records about one `session.state` a second, so a sidecar that handles every event can fall minutes behind.
- Whatever your handler puts in `ctx.state` is saved for that session after each call, even a call that throws.

The events are `session.started`, `turn.started`, `turn.ended`, `session.state`, `session.finished` and `session.ended`.

## A minimal sidecar

Save this as `~/.team-machine/config/schedules/turn-count.ts`. It counts turns and writes a summary on every tenth one.

```ts
import { defineSchedule, sidecar } from 'team-machine'
import { standing } from 'team-machine/defaults/lib/schedule'

interface State { turns?: number; cursor?: number }

const turnCount = sidecar<State>({
  events: ['turn.ended'],
  match: (session) => session.kind === 'worker',
  async onEvent(ctx) {
    ctx.state.turns = (ctx.state.turns ?? 0) + 1
    if (ctx.state.turns % 10) return
    const { items, through } = await ctx.transcript.since(ctx.state.cursor ?? 0)
    await ctx.write({
      summary: { headline: `${ctx.state.turns} turns`, body: `${items.length} new transcript items` },
      through_seq: through,
    })
    ctx.state.cursor = through
  },
})

export default defineSchedule({ always: true, run: standing(turnCount) })
```

The daemon picks up the file on its own. The script's output, including anything it logs with `console.log`, goes to `~/.team-machine/scripts/standing/hook-<id>/output.log`. Add `machines: [...]` to the schedule to run the sidecar on only some machines.

## What the handler gets

| Field | What it is |
| --- | --- |
| `ctx.event` | The session event, with `event` naming it and `payload` holding its details |
| `ctx.session` | The full session view, the same as `tm show record <session>` |
| `ctx.state` | This session's saved state in this sidecar. Change it in place. |
| `ctx.transcript.since(cursor)` | Redacted transcript items after an event cursor: user and agent messages, tool calls, questions and messages sent to the agent. It also returns `through`, the cursor to save for next time. Pass `{ maxEvents }` to read less. |
| `ctx.model.respond({ runner, input, instructions?, conversation? })` | Runs one model turn through a configured runner, such as `luna-medium`, using your subscription. It returns `text`, `usage` (`input`, `cached` and `output` tokens), the `account` used as `provider:name`, and a `conversation` id. |
| `ctx.quota.below(percent, provider, account?)` | `true` when the best usable account for that provider, or the `account` a reply returned, has less than `percent` left |
| `ctx.write({ title?, summary?, through_seq? })` | Writes a session title, a summary (`headline`, `body`, `topics`), or both |
| `ctx.tm` | The [TypeScript client](/guides/typescript-client) for anything else |
| `ctx.args` | The arguments you passed to `standing(script, args)` |

### Writing titles and summaries

`ctx.write` updates the records that `tm list`, `tm show summary`, search and the app already read, so a sidecar's output shows up everywhere. Titles are trimmed to one line of up to 80 characters, and a session someone named keeps its name. Topics are mapped onto the topic tags that `tm list --tag` filters on: `mobile`, `desktop`, `web`, `data`, `infra`, `design`, `auth`, `terminal`, `perf`, `refactor`, `test`, `docs`, `release` and `build`. Set `through_seq` to the cursor your summary covers, so readers can tell which part of the session it describes.

### Keeping model calls cheap

Every call to a runner carries about 5k tokens of its own instructions, so the transcript you send is the part you control. To continue a conversation, pass the `conversation` id from one reply into the next call. The whole history is sent again, so this is cheaper only while the provider still has it cached, which in practice means calls a few minutes apart. A conversation also expires after 30 idle minutes or when the sidecar restarts, and `respond` then throws an error whose `code` is `conversation_gone`. For calls 10 or more minutes apart, start a new conversation each time and include your last result in it.

Model calls run as Team Machine sessions marked `sidecars_off`, so a sidecar that skips those sessions in `match` never processes its own model calls. Launch a session with `--no-sidecars`, or set `sidecars: false` on an agent or runner, to keep sidecars away from it as well.

## The included example: session summaries

Team Machine ships `recipes/session-notes.ts` as an example, and it is off by default. It:

- writes a rolling summary once a turn ends with at least 4 new messages and 10 minutes since the last summary, plus a final summary when the session finishes
- sends the previous summary plus at most about 6k tokens of new transcript on each call
- uses the session's own runner and login, unless you pass `runner=<name>` or `account=<name>` to pick a different model or login

Pass `--dry` and it writes no summaries. It logs one JSON line per summary call with its token use instead, so you can see what summaries would cost before turning them on.

To enable it, put your own `schedules/session-notes.ts` in your tree. A file at the same path replaces the shipped one, and yours leaves out the shipped file's `export const enabled = false`:

```ts
// schedules/session-notes.ts
import { defineSchedule } from 'team-machine'
import { standing } from 'team-machine/defaults/lib/schedule'
import notes from 'team-machine/defaults/recipes/session-notes'

export default defineSchedule({
  always: true,
  run: standing(notes, ['--dry']),   // drop '--dry' to write summaries
})
```

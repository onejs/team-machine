---
title: Your tree
description: Everything Team Machine does on its own is set by one folder of small TypeScript files. A file's folder says what it is and its name is its id.
order: 2
---

Team Machine is configured by one folder, `~/.team-machine/config/`. Each file's folder says what it is, its name is its id, and its default export is a `define*` call. Nothing is registered anywhere else.

```
~/.team-machine/config/
  fleet.ts                  defineFleet: machines, accounts, providers, permissions, sizes, settings
  instructions.md           what every agent reads (becomes CLAUDE.md, AGENTS.md ...)
  models/sol.ts             defineModel: one model
  agents/lead/agent.ts      defineAgent: who to run, with what model and permissions
  agents/lead/instructions.md
  skills/<name>/SKILL.md    synced to every harness
  schedules/<name>.ts       defineSchedule: runs on its own
  events/<event>.ts         defineEvent: runs when something happens (session-finished.ts)
  rules/<decision>.ts       defineRule: a decision the engine enforces
  scripts/<name>.ts         defineScript: run with `tm run <name>` or from the app
  channels/<name>.ts        defineChannel: Telegram, Slack
```

Other folders (`lib/`, data files) are yours. The engine reads only the folders above. Files import the API from `team-machine`:

```ts
// models/sol.ts
import { defineModel } from 'team-machine'
export default defineModel({ provider: 'codex', id: 'gpt-6.2-sol', effort: { light: 'high', standard: 'xhigh', hard: 'max', max: 'max' } })
```

## Defaults and overrides

Team Machine ships this same tree as its defaults. A file of yours at the same path replaces the shipped file. `fleet.ts` is the exception: it merges over the shipped one key by key, and `null` removes a key. To build on a shipped file, import it:

```ts
// rules/placement.ts
import { defineRule } from 'team-machine'
import shipped from 'team-machine/defaults/rules/placement'

export default defineRule<'placement'>((ctx, request) => {
  const decision = shipped.decide!(ctx, request)
  return decision
})
```

Settings that `tm` commands change land in two data files instead of your TypeScript: `fleet.json` beside `fleet.ts` for fleet-wide values (accounts added with `tm account`, the cloud writer default), and `~/.team-machine/settings.json` for this machine alone (`tm context set`, the app's speech dictionary).

## Rules

A rule is a decision the engine asks for and then enforces. The engine passes what it observed (`ctx.state`: machines, load, accounts, sessions, windows) and a request, and the rule returns the decision.

| Rule | Decides |
| --- | --- |
| `placement` | which machine and shell a launch runs on |
| `session-parent` | where a new session sits in the session tree: a scheduled job under a standing agent, a lead in its folder |
| `account` | which accounts may take a launch, and how strongly to prefer each |
| `runner-select` | which model from a size's ladder a launch uses |
| `staffing` | which series of a lane are staffed next |
| `window` | whether a host admits heavy and quiet windows |
| `governor` | which processes the load governor pauses or resumes |
| `mail-delivery`, `respawn`, `owner-status`, `fleet-idle`, `process-hygiene`, `launch-prompt`, `resume-provider` | message timing, handoff limits, owner notes, idle alerts, reaping, launch briefs, resume summaries |
| `task-create`, `task-update`, `task-slots`, `session-resume` | gates that allow, warn or block those actions |
| `tool-call` | guards matched on every agent tool call |

Guards in `rules/tool-call.ts` are data the engine matches itself, so a tool call never waits for a script:

```ts
export default defineRule<'tool-call'>({
  guards: [{ id: 'force-push', match: '/git\\s+push\\b.*--force/', shell_aware: true, say: 'pull and merge first' }],
})
```

A rule file without a `decide` holds policy data the engine enforces natively (`command_placement`, `privilege`, `mail` ...).

## Schedules and events

```ts
// schedules/login-audit.ts
import { defineSchedule } from 'team-machine'
import audit from 'team-machine/defaults/recipes/login-audit'

export default defineSchedule({ every: '6h', machines: ['studio-64'], notify: 'delivery-desk', run: (ctx) => audit(ctx as never) })
```

`every` or `cron` sets the cadence. `always: true` keeps a watcher running and gives it the daemon client, durable state and the live event stream (`ctx.tm`, `ctx.state`, `ctx.events`). `command: [...]` runs a program instead of `run`. The shipped `recipes/` folder holds ready schedules (worktree sweep, disk sweeps, io watch, task notices, session notes ...) to enable this way.

An event file is named for its event: `events/session-finished.ts`, or `events/session-finished/<name>.ts` for several handlers.

## Agents and models

A model says what it is, and an agent says who to run.

```ts
// agents/lead/agent.ts
import { defineAgent } from 'team-machine'
export default defineAgent({ size: 'lg', effort: 'hard', permissions: 'manager', workspace: 'project' })
```

`model` names a file in `models/` or lists choices in order (`['sol', 'opus:high']`). `size` picks from that size's ladder in `fleet.ts` `sizes`. `standing: true` keeps one running. The agent's prompt is `instructions.md` beside it, and `skills/` beside it holds skills only that agent gets.

Settings › Models switches a model off by ending its file in your tree with `// tm model enabled: false` (a file holding only that line turns off a shipped model). An off model leaves pickers, runners and size ladders.

## Scripts

```ts
// scripts/commit.ts
import { defineScript } from 'team-machine'
export default defineScript({
  description: "Review and commit this session's owned work",
  menu: { surfaces: ['session'] },
  needs: { session: 'required', recentOutputLines: 100 },
  workers: [{ size: 'sm' }],
  async run(ctx, { source, agent, git }) { /* ... */ },
})
```

`tm run commit` runs it, and `menu.surfaces` puts it in the app's session menu. `agent()` launches workers within `workers` and `limits`. A script's name may not match a model, agent or size, so `tm run <name>` always means one thing. The shipped `land` script publishes a branch onto main, and a repository can bring its own.

## Repositories

A repository can carry its own tree in `.team-machine/`: agents, scripts, events and `rules/tool-call.ts` guards. It cannot define the fleet, models, schedules or other rules. A broken file in a repository switches off only that repository's additions.

Loading a repository's tree runs that repository's code, so only repositories you list load one. List each by its first commit (`git rev-list --max-parents=0 HEAD`), which every clone and worktree shares:

```ts
settings: {
  projects: { trusted: { contrast: '1aa503bb70eedcae9296c4a85d9f53c70e5b3ffc' } },
},
```

A repository you have not listed works with your own tree alone.

## Syncing

The synced context repository is this same tree: `tm context publish` on the writer and `tm context deploy --all` deliver every file to the same path on each machine, `instructions.md` and `skills/` to each harness, and files under `machines/<label>/` to that machine only. See [synced settings](/advanced/synced-settings).

## Moving from the old layout

The first start after upgrading converts `engine.yaml`, `engine.d/`, `runners/`, `providers/`, `permissions/`, `profiles/`, `workflows/` and `hooks.d/` into this tree. Engine settings keep their comments in `fleet/*.yaml` files that `fleet.ts` imports, and your old `scripts/` overrides move to `lib/`. The old files move intact into `config/.pre-tree/`. To roll back, move them back into `config/` before starting the previous version. A repository converts the same way from a Team Machine checkout: `bun packages/team-machine/src/migrate.ts project <repo>/.team-machine <out>`, then commit `<out>` in place of the old files.

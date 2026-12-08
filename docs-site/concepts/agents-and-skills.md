---
title: Agents, skills and sidecars
description: How to define reusable agents, sync skills to every provider and machine, and run sidecar scripts in the background.
order: 4
---

Agents, skills and sidecars are plain files outside the `tm` binary, so you can version, share and change them without rebuilding anything.

## Agents

An agent is a folder in [your tree](/concepts/the-tree): `agents/<id>/agent.ts` says who to run, and `instructions.md` beside it is the prompt. **Default** is the built-in agent with no extra prompt and standard permissions. An agent's model and size are only defaults, so you can pair any agent with any model or size on the CLI (`--profile`) or in the app's New Chat sheet.

A repository's agents live in `.team-machine/agents/<id>/`, and your own in `~/.team-machine/config/agents/<id>/`.

```ts
// agents/reviewer/agent.ts
import { defineAgent } from 'team-machine'

export default defineAgent({
  model: ['opus', 'sol'],
  permissions: 'worker',
  readOnly: true,
  workspace: 'project',
  label: 'reviewer',
})
```

```md
<!-- agents/reviewer/instructions.md -->
Review only the change you were given. You can read files and run read-only
commands. Return findings by file and line, or APPROVED.
```


```sh
tm profile list                  # active profiles and running status
tm profile show reviewer
tm profile edit reviewer         # edit the repository agent.ts
tm profile edit reviewer --global
tm profile start reviewer
tm profile stop reviewer
tm profile restart reviewer
tm run --profile project:reviewer
```

A proactive agent (`proactive: true`) gets its startup instruction as soon as it launches. An on-demand agent waits at an empty prompt until mail arrives, so restarting one costs no turns.

## Skills

A skill is a folder with a `SKILL.md`, plus any helper scripts or reference docs, that tells an agent how to do a recurring job. Claude Code, Codex and `agy` each read skills from their own directories. You keep one copy in your project (`.team-machine/skills/<name>/SKILL.md`), and Team Machine writes it into every provider's directory on the machines you choose.

```sh
tm context skill list            # project skills and staging status
tm context skill add             # stage project skills into synced settings
```

Staging copies the skill into your [synced settings](/advanced/synced-settings). Publishing and deploying then write it to each machine. Do not copy files into a provider's skill directory by hand: Team Machine owns those directories and reports any other copy as drift.

## Sidecars

A sidecar is a TypeScript script that subscribes to session events and runs alongside the daemon. The shipped `session-notes` recipe is one: once you enable it with a schedule file, it reads each session's new transcript and keeps the chat title and rolling summary up to date. Sidecars call models through Team Machine's local model API, and can check provider quota first with `quota.below`.

To change how summaries read or add your own watchers, such as cost alerts or release notes, write a sidecar. The daemon binary stays the same. See [write a sidecar](/guides/write-a-sidecar).

---
title: Block dangerous commands
description: Write a rule that stops an agent from running a command before it runs.
order: 5
---

A policy rule inspects tool calls before they run, the same way for every provider Team Machine wraps (Claude Code, Codex, `agy` and others). You write one rule instead of a hook format per CLI. When a rule blocks a call, the agent gets your `say` message and can try something else. A rule is a guardrail against predictable mistakes, not a security sandbox.

Guards live in `rules/tool-call.ts`. In `~/.team-machine/config/rules/tool-call.ts` they apply to every project. In a repository's `.team-machine/rules/tool-call.ts` they apply to that checkout, on top of yours.

## A first guard

```ts
import { defineRule } from 'team-machine'
import shipped from 'team-machine/defaults/rules/tool-call'

export default defineRule<'tool-call'>({
  guards: [
    ...shipped.guards!,
    {
      id: 'protect-root',
      match: '/(^|[;&|]\\s*)rm\\s+-[a-z]*r[a-z]*f?\\s+(\\/|~)(\\s|$)/',
      tools: ['Bash'],
      say: 'Recursive delete of / or ~ is blocked. Name the directory you mean.',
    },
  ],
})
```

Each guard checks the call against `match` before the tool runs. `tools` limits it to shell calls, and a blocked agent receives `say`. Spreading `shipped.guards` keeps the recommended guards. Leave it out to replace them.

## Narrow a guard

`unless` allows a matching form, and `cwd` limits the guard to matching directories.

```ts
{
  id: 'protect-remote-history',
  match: '/git\\s+push\\s+.*--force/',
  unless: '/--force-with-lease/',
  cwd: '/\\/projects\\/app(\\/|$)/',
  tools: ['Bash'],
  say: 'Force pushes are blocked here. Use --force-with-lease.',
}
```

## Git

A git shim sits first on the `PATH` of every session. It lets ordinary git through and stops commands such as `checkout`, `reset`, `clean` and `rebase` when they would destroy uncommitted work in a primary checkout. Linked worktrees are treated separately. See [worktrees and landing](/advanced/worktrees-and-landing).

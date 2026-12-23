---
title: Launch selectors
description: A launch selector lists profiles, models, efforts and size groups in order, so a launch keeps working when quotas shift.
order: 7
---

A launch selector (`--who`) is an ordered list of choices. Team Machine uses the first one that is healthy and has capacity, so a script, task series or schedule keeps working when one provider is out of quota or down.

## Selector syntax

- `group:<id>` draws one model from a size group (`group:sm`, `group:md`, `group:lg`, `group:xl`), favoring the account with the most quota to spare.
- `profile:<id>` (or qualified `profile:global:reviewer`) applies a profile's instructions, permissions and defaults.
- `model:<shorthand>` (such as `model:codex-high` or `model:claude-opus`) pins a specific model and optional effort shorthand.
- Unqualified names match runners and groups first, then profile names.

```sh
tm run --who profile:global:reviewer,codex-high,group:md --prompt "Review the patch"
tm session respawn my-session --who model:claude-opus --who group:lg --handoff handoff.md
```

Choices are tried in order against the target machine's admission rules and live account availability. A launch you start yourself falls through the list too, and if every choice is exhausted it still runs on an account that has no automatic headroom left.

## Where selectors work

The same selector list works everywhere Team Machine starts an agent:

- **Sizes (`fleet.ts`):**

```ts
sizes: {
  review: ['profile:global:reviewer', 'codex-high', 'group:md'],
}
```

- **Agents:** `model: ['codex-high', 'group:md']` in an `agent.ts` lists runners to try in order. The agent keeps its own prompt and permissions. Groups and profiles can nest, and a cycle fails validation.
- **Task series labels:** label a series `who:codex-high,group:md` and slots launch its workers with that list.
- **Scripts and schedules:** a script's `workers` and its `agent(prompt, { who: [...] })` calls take selectors and stay within their permission limits. Schedules pass the same `--who` flag to `tm run`.

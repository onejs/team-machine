---
title: Providers, accounts and runners
description: Use several subscriptions across Claude Code, Codex, OpenCode, Pi, Antigravity, Grok Build, Muse Code and fx. Automatic launches are routed by 5-hour quota, weekly quota and seats.
order: 2
---

- **Provider:** the coding CLI installed on the machine: Claude Code, Codex, OpenCode, Pi, Antigravity (`agy`, Gemini), Grok Build, Muse Code, or the built-in `fx` harness. Team Machine runs the provider's own CLI.
- **Account:** one isolated login for a provider, with its own credential directory (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `AGY_HOME`). Two accounts of the same provider never mix sessions or overwrite each other's tokens.
- **Runner (and group):** a provider as `fleet.ts` declares it, with its models in `models/`. `tm run claude` or `tm run codex` picks a runner, while `tm run --group lg` picks the best available runner and account in a size tier (`sm`, `md`, `lg`, `xl`). An [agent](/concepts/agents-and-skills) pairs instructions and permissions with any runner, group or model.

With several agents running, one subscription can hit its 5-hour or weekly limit well before the day is over. Team Machine syncs encrypted credentials to your machines and spreads automatic launches across every healthy login, so ten new workers do not all queue on one rate-limited account while another is nearly unused.

## Add OpenCode or Pi

A new install has runners for Claude Code, Codex and Antigravity. To run OpenCode or Pi, sign in with its own CLI, then add it to `~/.team-machine/config/fleet.ts`. This example adds both:

```ts
import { defineFleet } from 'team-machine'

export default defineFleet({
  providers: {
    opencode: {
      adapter: 'opencode',
      command: ['opencode'],
      mode: 'control',
      capture_provider_raw: true,
      defaults: { model: 'zai-coding-plan/glm-5.4' },
      presentation: { label: 'OpenCode', create_session: true },
    },
    pi: {
      adapter: 'pi',
      command: ['pi'],
      mode: 'control',
      capture_provider_raw: true,
      presentation: { label: 'Pi', create_session: true },
    },
  },
})
```

OpenCode also needs a file for each model you use, such as `~/.team-machine/config/models/glm.ts`. Use a name from `opencode models`:

```ts
import { defineModel } from 'team-machine'

export default defineModel({ provider: 'opencode', id: 'zai-coding-plan/glm-5.4' })
```

Run `tm context check` to check the files, then `tm run opencode` or `tm run pi`.

## Managing accounts

```sh
tm account status                      # sign-in state, 5h/weekly quota and resets
tm account status --refresh            # probe live quota from each provider
tm account status claude               # filter to one provider
tm account add claude work             # sign in and sync encrypted credentials
tm account add codex personal --default
tm account use codex work              # set preferred login for automatic launches
tm account env claude work             # print shell exports for manual use
```

### Use an API key

An API key works as an account too. The command reads the key from standard input, so it stays out of your shell history. On a Mac, copy the key and run:

```sh
pbpaste | tm account add claude api --api-key-stdin
```

A key bills for each use, so the account starts paused and automatic launches leave it alone until you unpause it.

### Manage accounts in the app

Open **Fleet**, or choose **Settings -> Models -> Manage in Fleet**, to sign in, pause or enable an account, and see how fast each one is using its limits. When a provider has given you a limit reset you haven't used, you can use it there.

Pause an account to keep automatic launches off it:

```sh
tm account pause claude work
tm account unpause claude work
```

A pause applies fleet-wide across paired machines unless you pass `--local`.

## How launches pick an account

When an automatic launch (a task slot, script, schedule, the daemon or a sub-agent) has no `--account`, the `account` rule scores every signed-in, unpaused account for that provider. The shipped rule weighs live 5-hour quota, weekly headroom and active seats, so bursts spread out.

An automatic launch that names `--account <name>` is refused if that account is paused, signed out or out of quota. It does not fall back to another login.

A launch you start yourself, from the terminal, phone or desktop app, is never refused for account state. It uses the account you chose, or the best one if you chose none, even when that account is paused or rate limited.

You can also pick a built-in account strategy with `--account-strategy`: `fixed`, `preferred_then_fallback`, `round_robin`, `least_used` or `manual`. For full multi-subscription setup, see [two subscriptions at once](/guides/two-subscriptions-at-once).

## Contributor accounts and repo scoping

If some logins are for open-source contributions, placement rules can limit those accounts or models to approved public repositories, so private code only goes to your private accounts.

## Local usage accounting

```sh
tm account usage --since 24h
```

`tm account usage` totals fresh input, cached input and output tokens by account, task lane and session. It reads local session logs and makes no provider API calls.

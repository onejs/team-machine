---
title: Providers, accounts and runners
description: Pool multiple subscriptions across Claude Code, Codex, OpenCode, Pi, Antigravity, Grok Build, Muse Code and fx with automatic 5-hour, weekly and seat-based routing.
order: 2
---

Three separate ideas decide what runs: the program, the login it uses, and how you launch it.

- **Provider:** the coding CLI installed on the machine: Claude Code, Codex, OpenCode, Pi, Antigravity (`agy`, Gemini), Grok Build, Muse Code, or the built-in `fx` harness. Team Machine runs the provider's own CLI.
- **Account:** one isolated login for a provider, with its own credential directory (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `AGY_HOME`). Two accounts of the same provider never mix sessions or overwrite each other's tokens.
- **Runner (and group):** a provider as `fleet.ts` declares it, with its models in `models/`. `tm run claude` or `tm run codex` picks a runner, while `tm run --group lg` picks the best available runner and account in a size tier (`sm`, `md`, `lg`, `xl`). An [agent](/concepts/agents-and-skills) pairs instructions and permissions with any runner, group or model.

With several agents running, one subscription can hit its 5-hour or weekly limit well before the day is over. Team Machine syncs encrypted credentials to your machines and spreads automatic launches across every healthy login, so ten new workers do not all queue on one rate-limited account while another is nearly unused.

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

Pause an account to keep automatic launches off it:

```sh
tm account pause claude work
tm account unpause claude work
```

A pause applies fleet-wide across paired machines unless you pass `--local`.

## How launches pick an account

When an automatic launch (a task slot, workflow, the daemon or a sub-agent) has no `--account`, the `account` rule scores every signed-in, unpaused account for that provider. The shipped rule weighs live 5-hour quota, weekly headroom and active seats, so bursts spread out.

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

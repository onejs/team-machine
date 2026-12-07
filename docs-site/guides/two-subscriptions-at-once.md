---
title: Two subscriptions at once
description: Pool multiple Claude, Codex or Gemini accounts across your fleet with automatic 5-hour, weekly and seat-based load spreading.
order: 1
---

With several agents running in parallel, one subscription hits its 5-hour or weekly limit long before you run out of work. Team Machine keeps each account in its own config directory (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `AGY_HOME`), so you can run several logins for the same provider on one machine or across a fleet.

This guide adds a second Claude account named `work`. Codex and Gemini (`agy`) work the same way.

## Add and sync the account

```sh
tm account add claude work
```

`tm account add` opens the provider's sign-in flow for that directory and syncs the encrypted credential to your paired machines. Pass `--default` to make it the provider's default account.

Check sign-in state, 5-hour and weekly quota and reset times for every account:

```sh
tm account status --refresh
```

## Spread launches across accounts

Without `--account`, automatic launches (task slots, workflows, sub-agents and scheduled jobs) score every signed-in, unpaused account for the provider by 5-hour quota, weekly headroom and active seats. Eight workers launched at once spread across your healthy subscriptions instead of rate-limiting one login.

You can also name an account or a pool:

```sh
tm run claude --account work
tm run claude --account personal
tm run claude --account-pool work,personal --account-strategy least_used
```

The strategies are `fixed`, `preferred_then_fallback`, `round_robin`, `least_used` and `manual`. `tm account use claude work` sets the preferred account for automatic agents. To change the scoring itself, for example to weight 5-hour limits over weekly ones, add `rules/account.ts` to your tree (see [your tree](/concepts/the-tree)).

## Pause an account

```sh
tm account pause claude work
tm account unpause claude work
```

A pause takes the account out of automatic routing on every machine. Pass `--local` to pause it on this machine only.

A launch you start yourself is never blocked for account state. From the terminal, iPhone or desktop app, it runs on the account you chose even if that account is paused or near its limit.

## See what each subscription spent

```sh
tm account usage --since 24h
```

Usage reads local session logs, so it makes no API calls. It breaks down fresh input, cached input and output tokens by account, lane, agent, group and session. Use `--by account` (or `session`, `lane`, `agent`, `group`) to show one table.

## Use a named account in your own shell

`tm account env claude work` prints the shell exports that point at that account's home, so you can run the provider's CLI by hand as that account.

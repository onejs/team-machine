---
title: "tm account"
description: "Select and inspect provider accounts"
order: 2
---

```text
Select and inspect provider accounts

Usage: tm account <COMMAND>

Commands:
  add      Add an account, sign in, and sync it to the fleet
  env      Print shell exports for an account selector
  login    Sign in again and sync an existing account
  pause    Pause an account so automatic routing skips it
  remove   Remove an account and its encrypted fleet snapshot
  status   Table of configured accounts: sign-in, rate limits, reset, staleness [aliases: list, ls]
  unpause  Clear a manual pause; status becomes unknown until refreshed
  usage    Fresh input, cached input and output tokens by account, lane, agent, group or session
  use      Persist the active provider account for daemon-spawned agents
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm account add

```text
Add an account, sign in, and sync it to the fleet

Usage: tm account add [OPTIONS] <PROVIDER> <ACCOUNT>

Arguments:
  <PROVIDER>
  <ACCOUNT>

Options:
      --home <PATH>
      --config-dir <PATH>
      --default            Make this the provider default account
  -h, --help               Print help
```

## tm account env

```text
Print shell exports for an account selector

Usage: tm account env <PROVIDER> [SELECTOR]

Arguments:
  <PROVIDER>  configured account provider
  [SELECTOR]  active, other, or a configured account name

Options:
  -h, --help  Print help
```

## tm account login

```text
Sign in again and sync an existing account

Usage: tm account login [OPTIONS] <PROVIDER> <ACCOUNT>

Arguments:
  <PROVIDER>
  <ACCOUNT>

Options:
      --oauth-token-stdin  Read a Claude setup token from stdin
  -h, --help               Print help
```

## tm account pause

```text
Pause an account so automatic routing skips it

Usage: tm account pause [OPTIONS] [PROVIDER] [ACCOUNT]

Arguments:
  [PROVIDER]  configured account provider
  [ACCOUNT]   configured account name

Options:
      --all    Every configured account, or every account of PROVIDER when one is named
      --local  Change only this machine; by default every machine in the fleet roster takes it
      --json   Emit JSON
  -h, --help   Print help
```

## tm account remove

```text
Remove an account and its encrypted fleet snapshot

Usage: tm account remove <PROVIDER> <ACCOUNT>

Arguments:
  <PROVIDER>
  <ACCOUNT>

Options:
  -h, --help  Print help
```

## tm account status

```text
Table of configured accounts: sign-in, rate limits, reset, staleness

Usage: tm account status [OPTIONS] [PROVIDER] [ACCOUNT]

Arguments:
  [PROVIDER]
          configured account provider; omit for every provider

  [ACCOUNT]
          configured account name

Options:
      --refresh [<WHICH>]
          Probe the provider before printing status; `due` probes only stale readings, as a scheduled pass

          Possible values:
          - all: every named account, now
          - due: readings older than the refresh interval, with timer-safe probes only, as a scheduled pass runs it

      --json
          Emit JSON

  -h, --help
          Print help (see a summary with '-h')
```

## tm account unpause

```text
Clear a manual pause; status becomes unknown until refreshed

Usage: tm account unpause [OPTIONS] [PROVIDER] [ACCOUNT]

Arguments:
  [PROVIDER]  configured account provider; omit with --all
  [ACCOUNT]   configured account name; omit with --all

Options:
      --all    Every paused account, or every paused account of PROVIDER when one is named
      --local  Change only this machine; by default every machine in the fleet roster takes it
      --json   Emit JSON
  -h, --help   Print help
```

## tm account usage

```text
Fresh input, cached input and output tokens by account, lane, agent, group or session

Usage: tm account usage [OPTIONS]

Options:
      --since <SINCE>  Window to count, e.g. 24h or 7d [default: 24h]
      --top <TOP>      Rows to show per table [default: 8]
      --by <BY>        Show one table [possible values: account, session, lane, agent, group]
      --json           Output the full data as JSON
  -h, --help           Print help
```

## tm account use

```text
Persist the active provider account for daemon-spawned agents

Usage: tm account use <PROVIDER> <ACCOUNT>

Arguments:
  <PROVIDER>  configured account provider
  <ACCOUNT>   configured account name

Options:
  -h, --help  Print help
```

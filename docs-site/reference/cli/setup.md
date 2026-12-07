---
title: "tm setup"
description: "Set up Team Machine on this computer"
order: 16
---

```text
Set up Team Machine on this computer. Run `tm setup` to check installed agents, sign in and start the daemon.

Usage: tm setup [OPTIONS] [COMMAND]

Commands:
  check        Check the local installation and show how to fix problems
  git          Install git hooks + note sync so commits are tied to their Team Machine session
  messenger    Connect a Slack or Telegram bot
  permissions  Inspect or request macOS privacy grants for the installed daemon
  pin          Manage PIN authentication for CLI sends (set|status|verify|clear)
  retention    Inspect, plan, or apply ended PTY history retention
  shell        Install shell wrappers so agent CLIs run through Team Machine by default
  update       Install the latest Team Machine release
  help         Print this message or the help of the given subcommand(s)

Options:
      --yes
          Accept setup defaults without prompting

  -h, --help
          Print help (see a summary with '-h')
```

## tm setup check

```text
Check the local installation and show how to fix problems

Usage: tm setup check [OPTIONS]

Options:
      --json  Emit diagnostic results as JSON
  -h, --help  Print help
```

## tm setup git

```text
Install git hooks + note sync so commits are tied to their Team Machine session

Usage: tm setup git [OPTIONS]

Options:
      --repo <PATH>    Repository to set up (default: current directory)
      --remote <NAME>  Remote to sync Team Machine notes and task refs with
      --uninstall      Remove Team Machine git hooks and note-sync config
      --force          Back up and chain a pre-existing foreign hook instead of refusing
      --yes            Apply without prompting
      --dry-run        Print the plan without changing anything
  -h, --help           Print help
```

## tm setup messenger

```text
Connect a Slack or Telegram bot

Usage: tm setup messenger <COMMAND>

Commands:
  add-slack         Connect a Slack bot to a session or configured agent
  add-telegram      Start pairing a Telegram bot
  cancel-telegram   Cancel a pending Telegram pairing
  confirm-telegram  Complete pairing after sending the Telegram connection command
  help              Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm setup messenger add-slack

```text
Connect a Slack bot to a session or configured agent

Usage: tm setup messenger add-slack [OPTIONS] --session <TARGET> <ID>

Arguments:
  <ID>

Options:
      --session <TARGET>     Live session ID or slug, or a configured agent
      --team-id <TEAM_ID>    Require the bot to belong to this Slack workspace
      --owner <MEMBER_ID>    Use one private Slack DM with this member for messages, questions and shares
      --allow-channel-posts  Allow explicit top-level channel posts without an inbound thread
      --tokens-stdin         Read Slack botToken and appToken as JSON from stdin
  -h, --help                 Print help
```

## tm setup messenger add-telegram

```text
Start pairing a Telegram bot

Usage: tm setup messenger add-telegram [OPTIONS] --session <TARGET>

Options:
      --session <TARGET>  Live session ID or slug, or a configured agent
      --token-stdin       Read the Telegram bot token from stdin
  -h, --help              Print help
```

## tm setup messenger cancel-telegram

```text
Cancel a pending Telegram pairing

Usage: tm setup messenger cancel-telegram <ID>

Arguments:
  <ID>

Options:
  -h, --help  Print help
```

## tm setup messenger confirm-telegram

```text
Complete pairing after sending the Telegram connection command

Usage: tm setup messenger confirm-telegram <ID>

Arguments:
  <ID>

Options:
  -h, --help  Print help
```

## tm setup permissions

```text
Inspect or request macOS privacy grants for the installed daemon

Usage: tm setup permissions <COMMAND>

Commands:
  grant   Ask macOS for grants from the installed daemon. Run this yourself in a terminal
  status  Read the daemon's privacy state without showing a system prompt
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm setup permissions grant

```text
Ask macOS for grants from the installed daemon. Run this yourself in a terminal

Usage: tm setup permissions grant

Options:
  -h, --help  Print help
```

## tm setup permissions status

```text
Read the daemon's privacy state without showing a system prompt

Usage: tm setup permissions status

Options:
  -h, --help  Print help
```

## tm setup pin

```text
Manage PIN authentication for CLI sends (set|status|verify|clear)

Usage: tm setup pin [COMMAND]

Commands:
  clear   Clear the configured PIN
  set     Set or update the Team Machine PIN
  status  Show PIN and biometric authentication status
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm setup pin clear

```text
Clear the configured PIN

Usage: tm setup pin clear

Options:
  -h, --help  Print help
```

## tm setup pin set

```text
Set or update the Team Machine PIN

Usage: tm setup pin set

Options:
  -h, --help  Print help
```

## tm setup pin status

```text
Show PIN and biometric authentication status

Usage: tm setup pin status [OPTIONS]

Options:
      --json  Output status as JSON
  -h, --help  Print help
```

## tm setup retention

```text
Inspect, plan, or apply ended PTY history retention

Usage: tm setup retention <COMMAND>

Commands:
  apply   Apply an unchanged reviewed plan id and arm future background sweeps
  plan    Dry-run the deterministic oldest-ended retention plan
  status  Show owner-computed PTY retention health and the current plan summary
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm setup retention apply

```text
Apply an unchanged reviewed plan id and arm future background sweeps

Usage: tm setup retention apply [OPTIONS] <PLAN_ID>

Arguments:
  <PLAN_ID>

Options:
      --json
  -h, --help  Print help
```

## tm setup retention plan

```text
Dry-run the deterministic oldest-ended retention plan

Usage: tm setup retention plan [OPTIONS]

Options:
      --json
  -h, --help  Print help
```

## tm setup retention status

```text
Show owner-computed PTY retention health and the current plan summary

Usage: tm setup retention status [OPTIONS]

Options:
      --json
  -h, --help  Print help
```

## tm setup shell

```text
Install shell wrappers so agent CLIs run through Team Machine by default

Usage: tm setup shell [OPTIONS]

Options:
      --shell <SHELL>   Shell to configure: auto|zsh|bash [default: auto]
      --bin-dir <PATH>  Directory for generated wrapper scripts (default: ~/.team-machine/bin)
      --wrap <LIST>     Comma-separated agent commands to wrap: claude,codex,opencode,pi,grok,agy,muse [default: claude,codex]
      --daemon <MODE>   Optional daemon install: none, or the platform supervisor (launchd on macOS, systemd on Linux) [default: none]
      --yes             Accept defaults without prompting
      --dry-run         Print the install plan without writing files
  -h, --help            Print help
```

## tm setup update

```text
Install the latest Team Machine release

Usage: tm setup update [OPTIONS]

Options:
      --channel <CHANNEL>  Release channel (defaults to the installed channel) [possible values: stable, nightly]
  -h, --help               Print help
```

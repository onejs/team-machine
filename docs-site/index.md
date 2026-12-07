---
title: Team Machine
description: Native, fast, local-first app for running coding agents on your own machines. Multi-account, multi-machine, nothing hosted.
order: 1
---

Team Machine runs coding agents on the machines you own. It wraps the real CLIs for **Claude Code**, **Codex**, **OpenCode**, **Pi**, **Antigravity (`agy`)**, **Grok Build**, **Muse Code** and **`fx`**, plus plain shells, so each keeps its own terminal, hooks and subscription.

Each machine runs one `tm` binary that contains the daemon, a live sync engine on SQLite and the web app. The macOS, Linux, iOS and web apps update live from your own machines. There is no hosted service and no account to create. Start with two chats on your laptop, or spread work across spare Macs, Linux builders and CI runners.

## Why it exists

Most agent apps are a browser window around a few local threads. That stops working once you run several sessions at once:

- An Electron window streaming active transcripts and diffs slows down the laptop you are typing on.
- One subscription hits its limit while another sits unused.
- Reviewing edits, running terminal commands and opening PRs splits across three tools.
- Heavy builds starve the live sessions on the same machine.
- Agents waste turns polling builds or asking each other for status.

## What it does

- **Fast native apps.** AppKit on macOS (macOS 27+, Apple silicon) with Ghostty terminals and screen sharing, GTK4 on Linux with VTE terminals, UIKit on iOS with voice dictation and tactile skins, and a built-in web app. Switch between active chats without stutter, read live transcripts, and review diffs with one-click Commit, Push and Open PR.
- **Local-first and self-hosted.** Everything runs from the `tm` binary on each machine, with no Postgres, separate server or sign-up. Remote access is optional and runs on your own Cloudflare account. History is encrypted (XChaCha20-Poly1305) before it leaves your machines, so Cloudflare cannot read it.
- **Multi-account routing.** Each login gets its own credential home (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `AGY_HOME`), synced encrypted across machines. Automatic launches score accounts by 5-hour quota, weekly headroom and active seats, so bursts spread evenly. A launch you start yourself is never blocked by account state.
- **Multi-machine placement.** Sessions go to the machine with free CPU, memory and disk. `heavy` windows queue builds, `quiet` windows hold background work during benchmarks, and `--execution-target` runs a Mac session's shell commands on a Linux builder.
- **Model switching mid-task.** `tm session respawn --handoff` moves a task to another model or machine. Returning to an earlier provider resumes its native thread with only the turns in between.
- **Leads, workers and task slots.** Task trees with `--blocked-by` dependencies, claims that hold across machines, and worker slots that start the next ready task. Workers record progress on their task instead of messaging, `tm wait` puts a lead to sleep without spending tokens until work settles, and your replies reach it right away.
- **One folder of configuration.** Models, agents, schedules, rules and shell guardrails are small TypeScript files in `~/.team-machine/config/`, synced across machines from one Git repository. See [your tree](/concepts/the-tree).
- **Provenance and approvals.** `tm git why line <file:line>` and `tm git why commit <sha>` name the session, model, prompt and task behind a change. `tm share` sends screenshots, localhost previews and approval cards to your phone, `tm app secret` passes one-time secrets sealed by Face ID, and Slack and Telegram bridges carry the same messages.

## Start in two minutes

You need one signed-in provider, such as Claude Code or Codex. No cloud account or config file is required.

Download the [Mac app](/downloads/TeamMachine.dmg) (macOS 27+, Apple silicon), or install the CLI:

```sh
curl -fsSL https://teammachine.sh/install.sh | sh && ~/.local/bin/tm setup
```

Then open the built-in web app with `tm app open`, or start a terminal session with `tm run claude`.

## Where to start

1. [Install Team Machine](/getting-started/install), either by pasting the setup prompt into your current coding agent or running the command above.
2. [Run your first session](/getting-started/first-session) in the Mac or web app, or from the CLI.
3. [Connect your iPhone and remote access](/getting-started/phone-and-web).
4. When you want to run a team of agents on one project, read [Scale a project with leads, workers and slots](/guides/scale-a-lane-with-slots).

To customize what Team Machine decides on its own, see [your tree](/concepts/the-tree). To script it from outside, see the [TypeScript client guide](/guides/typescript-client) or [MCP setup](/guides/mcp).

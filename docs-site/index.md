---
title: Team Machine
description: Run coding agents across all your machines and accounts with native apps for Mac, Linux, iOS and web. Self-hosted on your own hardware.
order: 1
---

Team Machine runs coding agents across the machines and accounts you own. It wraps the real CLIs (**Claude Code**, **Codex**, **OpenCode**, **Pi**, **Antigravity**, **Grok Build**, **Muse Code**, **`fx`** and plain shells), so each agent keeps its own terminal, hooks and subscription.

One `tm` binary on each machine runs the daemon, SQLite sync and web app. There is no hosted service and no account to create.

## Built for multi-machine, multi-account fleets

- **Load-aware placement and execution windows.** Sessions go to the machine with free CPU, memory and disk. Heavy windows queue compiles and tests so parallel builds stop locking up your host. Quiet windows drain builds and pause background noise for clean profiling and benchmarks.
- **Multi-account quota pooling.** Pool logins across Claude, Codex, Gemini and Grok, synced encrypted across machines. Automatic launches pick the account with the most 5-hour and weekly headroom. Any session you start yourself is never blocked by account state.
- **Remote shell execution.** Keep an agent and its login on your Mac while its shell commands run on a fast Linux box (`--execution-target`), or switch a live session's execution host mid-run (`tm session shell`).
- **Move sessions across machines and models.** Move an idle session (and its child workers) to another machine with its Git worktree, uncommitted edits and warm prompt cache intact. Switch models mid-task with `tm session respawn --handoff`. Returning to an earlier provider resumes its native thread with only the turns in between.
- **Worktrees and commit provenance.** Background agents run in isolated Git worktrees with `.env` files copied in and safe landing onto `main`. `tm git why` traces any commit or line back to the exact session, model and prompt that wrote it.

## Native apps for Mac, Linux, iOS and web

Every app syncs live from your daemon. Switch between dozens of active chats without lag, put chats, terminals and diffs side by side in Split View, and commit or open a PR from the diff. `tm share` sends screenshots, videos, localhost previews and one-tap approval cards straight to your inbox.

On iPhone, another session's update or terminal pops up in a floating PiP card while the docked bottom sheet stays right under your active chat. Check recent chats, machine load or account headroom, answer a second session, and drop back into the first one in a few taps without losing your place.

## Drop-in configuration

Everything Team Machine does on its own lives in `~/.team-machine/config/`. Each folder sets what a file is and each file exports a `define*` call, with nothing registered anywhere else:

- `fleet.ts` for machines, accounts, sizes and settings
- `models/` and `agents/` for reusable models and agent setups
- `rules/` for placement, account scoring, window admission and tool-call guardrails
- `schedules/` and `events/` for background jobs and event handlers
- `scripts/` for custom commands (`tm run <name>`) and app menu actions
- `skills/` and `instructions.md` synced to every harness

Shipped defaults cover the whole tree. Drop a file at the same path to override any decision or add your own script, and sync the folder across machines with Git. See [your tree](/concepts/the-tree).

## Private and self-hosted

Nothing leaves your local network by default. For access away from home, connect through your own Cloudflare account with end-to-end encryption so transcripts, tasks and commands stay unreadable outside your machines.

## Start in two minutes

Download the [Mac app](/downloads/TeamMachine.dmg) (Apple silicon, macOS 27+), install the [iOS app](https://apps.apple.com/app/team-machine/id6778793243), or install the CLI:

```sh
curl -fsSL https://teammachine.sh | sh && ~/.local/bin/tm setup
```

Then run `tm app open` for the built-in web app, or `tm run claude` in a project folder.

## Next

1. [Install Team Machine](/getting-started/install) (CLI or paste-in agent setup prompt)
2. [Run your first session](/getting-started/first-session)
3. [Set up desktop, web, iPhone and remote access](/getting-started/phone-and-web)
4. [Customize your tree](/concepts/the-tree)
5. [Scale a project with leads, workers and slots](/guides/scale-a-lane-with-slots)

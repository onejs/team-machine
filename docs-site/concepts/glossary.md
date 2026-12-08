---
title: Glossary
description: Plain definitions for the concepts and commands used across Team Machine.
order: 9
---

**Account.** One isolated login for a provider, stored in its own config directory (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `AGY_HOME`) so multiple subscriptions never overwrite each other.

**Agent.** A folder in your tree (`agents/<id>/agent.ts` plus `instructions.md`) pairing a prompt, permissions, workspace and default model. Selected with `--profile`.

**Claim fence.** A task-store guard that refuses status or release writes from an agent whose task claim was superseded, while still allowing notes and human or lead overrides.

**Daemon.** The background `tm daemon serve` service on each machine. The CLI, web app, macOS app, Linux app, iOS app and paired peer machines all talk to it.

**Execution target.** A remote machine bound to a session (`--execution-target <host>` or `tm session shell <host>`) so the agent's shell commands run on that builder while the session lives wherever you started it.

**Execution window.** A per-machine slot (`--window heavy` or `--window quiet`) that keeps parallel builds from starving agents or skewing benchmarks.

**Group.** A configured size tier or set of runners (`sm`, `md`, `lg`, `xl`) that `tm run --group` picks from based on live account and machine headroom.

**Handoff.** Passing a concise brief (or full context) from one session to a successor via `tm session respawn --handoff` or `tm session handoff`, keeping lineage, slug and task ownership intact.

**Inbox.** The shared queue of questions, visual shares and updates synced across your CLI, phone and desktop apps.

**Machine.** Any Mac or Linux computer running the Team Machine daemon. Paired machines share one live session list, task board and share catalogue.

**Mail throttle.** A per-session coalescing window (`tm session inbox throttle`) that batches automated agent messages into one delivery while letting human messages and priority blockers through immediately.

**Model.** One file in `models/` naming a provider, its model id and how each effort maps to that provider.

**Provider.** The native coding CLI Team Machine runs: Claude Code, Codex, OpenCode, Pi, Antigravity (`agy` / Gemini), Grok Build, Muse Code, or the embedded `fx` harness.

**Provider thread.** A harness's native conversation ID stored per provider:account across session respawns, letting Team Machine resume an earlier provider thread with only delta turns when switching back.

**Question.** An inbox item awaiting your decision. Answers are persisted on the server and retrievable later by question ID or share ID (`tm share show <id>`).

**Relay.** The optional encrypted sync service that connects your phone and browser to your machines away from home. See [relay and security](/advanced/relay-and-security).

**Rule.** A file in `rules/` that makes one decision the engine enforces: placement, accounts, staffing, windows, tool-call guards.

**Schedule.** A file in `schedules/` the daemon runs on a cadence (`every`, `cron`) or keeps running (`always: true`).

**Script.** A file in `scripts/` run on demand (`tm run <name>`, the app's menus) that can run shell steps and fan out agents.

**Session.** One supervised run of a coding agent with live state tracking, structured transcript, mailbox and detachable PTY (`F12`).

**Share.** A final reply, screenshot, folder, video, interactive markdown doc, URL or local port sent to your apps via `tm share`.

**Sidecar.** A TypeScript script that watches session events outside the `tm` binary, such as `session-notes`, which writes chat titles and summaries.

**Skill.** A folder containing a `SKILL.md` procedure synced across every configured provider on selected machines via `tm context`.

**Slot.** An auto-filling worker seat (`tm task slots`) that launches and refills ready task series under a lane automatically.

**Synced settings.** The Git repository at `~/.team-machine/context` that holds your tree, instructions and skills. `tm context` deploys it to every machine.

**Task.** A persistent work item with dependencies, live claims, claim fences and linked sessions/commits, backed by local storage, live sync, Git refs or cloud authority.

**Tree.** The one folder (`~/.team-machine/config/`) of `define*` files that configures Team Machine. See [your tree](/concepts/the-tree).

**Wait.** A wake condition (`tm wait --exec`, `--session`, `--board`) that lets a session sit idle, using no tokens, until the event happens.

**Worktree.** A managed Git checkout made by `tm git worktree add` or `tm run --worktree`. It gets your local environment files on creation and is removed once merged.

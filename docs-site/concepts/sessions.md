---
title: Sessions
description: How sessions run, and how to inspect, message, move and wait on them.
order: 1
---

A session is one run of a coding agent, such as Claude Code, Codex or `agy`, started through Team Machine. The agent's real CLI runs inside a terminal proxy, so the terminal behaves as usual. Meanwhile the daemon records structured turns and tracks whether the agent is working, idle, waiting on you or errored. It also runs sidecars that keep a rolling title and summary, and makes the session available to your phone, the desktop app and other agents.

Every session has a short ID and a readable slug. `tm session rename <session> <name>` changes the slug, and `latest` always means the most recently started session.

## Find, inspect and search sessions

```sh
tm list                        # live and recently closed sessions in this repo
tm list --all                  # every repository across your fleet
tm list --ended                # include archived sessions
tm list --history --since 3d   # recent sessions including closed ones
tm show summary <session>      # rolling title and summary
tm show context <session>      # summary plus cleaned terminal tail
tm show turns <session>        # messages, tool calls and questions
tm show changes <session> --diff
tm show tail <session> -f      # live raw transcript
tm search "auth bug" --since 3d
```

`tm search` searches turns and summaries across sessions. Pass `--archive` to search older history.

## Interact with a live session

```sh
tm attach <session>            # take over the live terminal (F12 detaches)
tm send <session> "check the other call site"
tm session answer <session> --option-index 0
tm session input key <session> down enter
tm session interrupt <session>
tm session continue <session>
tm stop <session>
```

`tm send` goes through the session's mailbox, so it never types over a draft you have not sent or into an open prompt menu. `tm session answer` answers a question the agent asked in its terminal, and `tm session input` drives terminal menus without attaching.

To stop several sessions at once, name the set with `--scope <scope>`, `--all` or `--idle-headless`. A bare `tm stop` with no target is refused.

## Mailboxes and inbound throttles

Every session has a mailbox that persists and works across machines. An inbound throttle batches messages from agents and automated wakes into one delivery window. Messages from people still arrive immediately.

```sh
tm session inbox throttle <session>              # inspect current window
tm session inbox throttle <session> --interval 10m
tm session inbox throttle <session> --flush      # deliver queued mail now
tm session inbox throttle <session> --off
```

Held mail can also ride along with the next prompt instead of starting a turn of its own. `tm send <session> --priority "Blocker: ..."` skips the throttle for a message that cannot wait.

## Resuming and switching models mid-task

```sh
tm session resume                  # reopen the most recently closed session in this repo
tm session resume "login flake"    # find by description, attach if live or relaunch
```

Resuming uses the provider's own resume and keeps the session's ID, parent, profile and account.

To change model, effort level or machine partway through a task, use `tm session respawn`:

```sh
tm session respawn <session> --who model:claude-opus --handoff handoff.md
tm session respawn <session> --resume --machine desk
```

- `--handoff <file>` starts a fresh run from your short handoff note. The session keeps its lineage, tasks and slug.
- `--resume --machine <host>` moves an idle, detached session to another machine, recreating its managed Git worktree (branch, commit, and staged, unstaged and untracked files) and keeping its ID, parent and warm prompt cache when the account and provider version match. Add `--tree` to move its children too.

Switching back to a provider the session used earlier picks up where that provider left off. Team Machine remembers each provider's native thread, so a session that goes Claude, then Codex, then Claude again resumes the first Claude thread and passes it only the Codex turns in between.

## Run shell commands on another machine

Keep the agent, provider login and file tools on your launch machine while running its shell commands on another host. Pass `--execution-target <host>` at launch, or switch a live session with `tm session shell <host>`, and every shell command runs on that builder against a synced worktree. Use `tm session shell local` to switch back.

## Parent sessions and finishing cleanly

A session launched by another session becomes its child, and `tm stop <lead>` stops the lead and every worker under it. Move a session to a new parent with `tm session parent <session> <parent>`, or detach it with `tm session parent <session> --root`.

When a worker is done, `tm finish --handoff <file>` records its final summary, releases its claims and tells its parent.

## Wait without polling

To follow a build, another agent or a task board, arm a wait and end the turn. Team Machine wakes the session when the condition is met:

```sh
tm wait --exec 'bun test'                # wake when a command exits
tm wait --reply <worker>                 # wake when a worker replies, finishes or stalls
tm wait --board <lane-task> --digest 1h  # wake on a task board digest
tm session wake <session> -m "check deploy" --in 15m
```

---
title: Tasks and slots
description: Tasks have dependencies and claims, worker slots start the next ready one, and the board is stored locally, synced live or kept in Git.
order: 5
---

A task has a title, status, brief, priority, parent, dependencies, notes, a claim, and linked sessions and commits. Agents use tasks to agree on who owns what, and to keep standing directions across restarts.

## Everyday task commands

```sh
tm task create "Fix the login redirect" --body "Acceptance: ..." --priority high
tm task create "Subtask" --parent <lane-id> --blocked-by <prereq-id>
tm task list
tm task list --ready
tm task list --parent <lane-id>
tm task show <id>
tm task update <id> --claim --status in_progress
tm task update <id> --note "Root cause is the cookie domain"
tm task update <id> --owner-status "landed: redirect fix on main"
tm task update <id> --status done
tm task link <id> --session <session> --commit <sha>
```

Statuses are `open`, `in_progress`, `blocked`, `done` and `canceled`. `tm task list` hides finished tasks unless you pass `--all`. Worktrees share their repository's task board, and `--global` puts a task in a lane on this machine that every folder can see.

## Claims

A claim holds a task across every machine. A second claim is refused and names the current holder. If a worker stalls and another agent takes the task over, the old claimant can still add notes but can no longer change the status or release the claim.

## Dependencies and critical paths

```sh
tm task create "Ship it" --blocked-by <prerequisite-id>
tm task update <id> --blocked-by <prerequisite-id>
tm run task-chains label=<label>
```

A task with an unfinished prerequisite stays blocked and becomes ready when the last prerequisite closes. `tm task list --ready` shows what can start now, and `tm run task-chains` prints the dependency order and the longest unfinished chain.

## Auto-filling worker slots

Group a lane's open work into small series under a lane task, then set how many workers run on it. When a worker finishes a task, it gets the next ready one, or Team Machine fills the open slot:

```sh
tm task slots <lane-id> --limit 3 --group lg --effort standard
tm task slots <lane-id> --preview
```

- Series labels such as `who:codex-high,group:md`, `model:<name>`, `effort:<level>`, `compact:<tokens>` or `needs-mac` set the model, effort, context budget and machine for a series.
- When every slot is busy, new tasks wait behind the running series rather than starting extra workers.
- A lead can follow the lane with `tm wait --board <lane-id> --digest 1h` instead of polling.

## Owner status

Use `--owner-status` to show a one-line `landed:`, `needs:` or `blocked:` summary on the board and in the app.

```sh
tm task update <lane-id> --owner-status "needs: approve homepage copy"
```

## Choosing a task store

- **Local** (the default on a fresh install): stored on this machine. Needs no Git remote or cloud account.
- **Live sync** (`tasks.store: zero`): the fleet coordinator keeps the board in SQLite and syncs it live to your other machines and the phone, Mac and web apps. Claims work across machines without a Git push per edit.
- **Git refs** (`tasks.store: git`): tasks live under `refs/team-machine/tasks/<id>` in your repository, and `tm setup git` fetches them. Claims are confirmed against the remote, and other edits save locally and sync in the background. Task history travels with the repository.
- **Cloud** (`tasks.store: cloud`): the cloud task authority, for lanes that span deployments.

---
title: Synced settings
description: Keep prompts, skills, profiles, policy scripts and workflows identical across every Mac and Linux machine, with live change notices.
order: 3
---

With more than one machine, editing instructions, skills or rules by hand on each one drifts quickly. Team Machine keeps them in one Git repository at `~/.team-machine/context` and deploys checked snapshots into `~/.team-machine/config/` and each provider's skill directories.

Give `~/.team-machine/context` a private Git remote so every change has history.

```sh
tm context check           # validate local config and synced checkout
tm context plan --all      # preview creates, updates and removals across machines
tm context apply           # apply the validated snapshot locally
tm context status --all    # inspect source, desired and applied state fleet-wide
tm context diff            # inspect exact diffs for managed files
```

`tm context apply` only touches files it manages and never overwrites anything else.

## Share a project skill across every provider and machine

```sh
tm context skill list
tm context skill add
tm context publish
tm context deploy --all
```

- `skill add` stages project skills from `.team-machine/skills/` into `~/.team-machine/context`.
- `publish` runs the schema and secret checks, then commits and pushes the context repository.
- `deploy` sends the snapshot to the machine named by `--machine`, or to every machine with `--all`, and writes each skill into Claude Code's, Codex's and `agy`'s skill folders.

## Live notices when synced rules or tasks change

Running agents can learn about a changed instruction or task without a restart. Both notices are off until you enable them:

- **`context_notice`**, a policy section in a rule file: `tm context deploy` adds a short diff of changed instructions or skills to each live session's next turn.
- **The `task-notice` recipe**, enabled with `schedules/task-notice.ts`: when someone else edits a task a session has claimed, or a piece under it, that session gets a one-line notice at its next turn.

## Single writer and proposals

One machine is the writer for `~/.team-machine/context`. Move that role with `tm context authority transfer --to <machine-id>`. Other machines propose changes instead of pushing, which avoids merge conflicts:

```sh
tm context propose <path> -m "why"
tm context proposals           # review on the writer machine
tm context accept <id>
tm context reject <id>
```

If a peer refuses deployment because of a local edit, preserve that edit with `tm context propose <path>`, restore the managed copy with `tm context restore --from applied <path>`, and redeploy.

## The context repository is your tree

`~/.team-machine/context` has the same layout as `~/.team-machine/config/` ([your tree](/concepts/the-tree)). Every file goes to the same path on each machine. `instructions.md` also becomes each harness's global instructions, and `skills/<name>/` each harness's skill. A file under `machines/<label>/` goes to that machine only.

Values that `tm` commands set for one machine live in `~/.team-machine/settings.json`. Project overrides stay in `.team-machine/config.yaml`.

```sh
tm context get terminal.session_log_retention_days
tm context set terminal.session_log_retention_days 7
tm context edit
tm context import preferences.yaml
tm context explain engine/placement/per_session_cost
tm context schema
```

The engine has no built-in timers. A sweep age, grace period or background loop runs only when your tree or the shipped tree sets it. See the [configuration reference](/reference/config).

Store sensitive values such as a tunnel PIN under `~/.team-machine/secrets/` and reference only the filename (for example `tunnel.pin_file`).

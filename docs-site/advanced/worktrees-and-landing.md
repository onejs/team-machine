---
title: Worktrees and landing
description: Give every agent its own checkout that is set up quickly, cleaned up automatically, checked for drift and landed safely on main.
order: 2
---

Two agents in one checkout overwrite each other's files and switch branches under each other's builds. Team Machine makes a Git worktree per task cheap, keeps uncommitted work safe when a tree is removed, and lands finished commits onto `main`.

## Managed worktrees

```sh
tm run --group lg --worktree fix-login --prompt "Fix the login redirect"
tm git worktree add fix-login --base main
tm git worktree list
tm git worktree remove fix-login
tm git worktree prune --apply
```

- `tm git worktree add` creates `<project>-<slug>` under your worktree root (default `~/.worktrees`) on branch `tm/<slug>`. It copies your `.env` files and any gitignored paths listed in `.worktreeinclude`, such as `node_modules`. On APFS the copies are copy-on-write clones, so a new tree takes seconds and almost no disk.
- Creation stops if it would push free disk below the machine's floor. `worktree.max_per_lane` caps how many live trees one lane can have on a machine.
- `tm git worktree remove` deletes a clean, published tree right away and leaves a tree alone while another live session holds it. Anything else moves to `.trash` if it only holds rebuildable caches, or to `.archive` if it has uncommitted edits or ignored files matching `worktree.evidence_globs`.

## Fleet-wide drift detection

```sh
tm git drift
tm git drift --all-machines
```

`tm git drift` checks the checkouts on this machine, or on every paired machine, and lists uncommitted edits, unpushed commits, diverged branches and trees nobody owns.

## Safe landing (`tm run land`)

`land` is a script in the default tree (`scripts/land.ts`). It replays your commits onto a fresh `origin/main` in a separate clone, so uncommitted changes in your checkout never block a push:

```sh
tm run land                                   # land, then fast-forward main
tm run land dry_run=true                      # print the plan
tm run land check='bun test'                  # run a check before pushing
tm run land merge=true
tm run land commit=<sha>,<sha>
```

A repository that publishes another way (a merge queue, a pull request) puts its own `scripts/land.ts` in `.team-machine/`.

- `check` runs in the clean clone, and nothing is pushed unless it passes.
- A conflict stops the push and names the conflicting files.
- `merge=true` lands the branch as one merge commit, keeping the original commit SHAs.

## Recovery snapshots

```sh
tm git recovery preserve
```

`tm git recovery preserve` saves uncommitted work in your primary checkout to a `refs/recovery/<id>` Git ref. The daemon does the same for a wedged session's worktree before reclaiming it.

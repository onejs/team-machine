---
title: "tm git"
description: "Worktree, drift, recovery and why: Git work owned by sessions"
order: 8
---

```text
Worktree, drift, recovery and why: Git work owned by sessions

Usage: tm git <COMMAND>

Commands:
  drift     Inspect uncommitted, unpublished, diverged, and unowned Git work
  recovery  Archive uncommitted primary work or reconcile stale dirty checkouts
  why       Trace why a commit, line, or session exists
  worktree  Create, list, remove, and prune managed worktrees
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm git drift

```text
Inspect uncommitted, unpublished, diverged, and unowned Git work

Usage: tm git drift [OPTIONS]

Options:
      --machine <MACHINE_ID>  Inspect one federated machine by id or label
      --all-machines          Inspect every connected machine using owner-side projections [aliases: --all]
      --path <PATH>           Also inspect this local repository (repeatable)
      --project <PROJECT>     Filter by project id, name, or path
      --include-clean         Include clean rows in text output
      --refresh               Bypass the owner-local 60 second scan cache
      --path-limit <N>        [default: 50]
      --json                  Emit the bounded drift projection as JSON
      --check                 Exit nonzero when drift or incomplete evidence is present
  -h, --help                  Print help
```

## tm git recovery

```text
Archive uncommitted primary work or reconcile stale dirty checkouts

Usage: tm git recovery <COMMAND>

Commands:
  preserve   Archive uncommitted primary checkout paths to a recovery ref
  reboot     Restore sessions interrupted by the last reboot
  reconcile  Archive-first reconciliation of stale primary checkout paths
  help       Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm git recovery preserve

```text
Archive uncommitted primary checkout paths to a recovery ref

Usage: tm git recovery preserve [OPTIONS]

Options:
      --cwd <CWD>          Directory of the repository (defaults to current dir)
      --session <SESSION>  Session id or label
      --reason <REASON>    Reason for preservation
      --json               Print result as JSON
  -h, --help               Print help
```

## tm git recovery reboot

```text
Restore sessions interrupted by the last reboot

Usage: tm git recovery reboot [OPTIONS]

Options:
      --list  List candidates without restoring them
      --json  Print result as JSON
  -h, --help  Print help
```

## tm git recovery reconcile

```text
Archive-first reconciliation of stale primary checkout paths

Usage: tm git recovery reconcile [OPTIONS] [PATHS]...

Arguments:
  [PATHS]...  Specific paths to reconcile

Options:
      --cwd <CWD>        Directory of the repository (defaults to current dir)
      --ref <REF>        Existing verified archive ref containing exact variants
      --reason <REASON>  Reason for reconciliation
      --json             Print result as JSON
  -h, --help             Print help
```

## tm git why

```text
Trace why a commit, line, or session exists

Usage: tm git why <COMMAND>

Commands:
  checkpoint  Create, inspect, or list durable attribution checkpoints
  commit      Explain why a commit exists — the session(s)/prompt behind it
  commits     List commits attributed to a session
  line        Trace a source line (path:line) to the session/prompt that wrote it
  session     Trace what a session was asked to do — its launch/relay instruction + the human turn behind it
  help        Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm git why checkpoint

```text
Create, inspect, or list durable attribution checkpoints

Usage: tm git why checkpoint <COMMAND>

Commands:
  create   Freeze attribution for a commit into a durable record
  fork     Fork a linked session at the checkpoint event cursor
  inspect  Render a stored checkpoint
  list     List checkpoints in the current repo's scope
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm git why checkpoint create

```text
Freeze attribution for a commit into a durable record

Usage: tm git why checkpoint create [OPTIONS] <COMMIT>

Arguments:
  <COMMIT>  Commit-ish to checkpoint

Options:
      --repo <PATH>  Repository (default: current directory)
  -h, --help         Print help
```

## tm git why checkpoint fork

```text
Fork a linked session at the checkpoint event cursor

Usage: tm git why checkpoint fork [OPTIONS] <ID>

Arguments:
  <ID>  Checkpoint id (chk-…)

Options:
      --session <SESSION>  Linked session to fork
      --json               Emit the forked session metadata as JSON
  -h, --help               Print help
```

## tm git why checkpoint inspect

```text
Render a stored checkpoint

Usage: tm git why checkpoint inspect [OPTIONS] <ID>

Arguments:
  <ID>  Checkpoint id (chk-…)

Options:
      --json  Emit the checkpoint as JSON
  -h, --help  Print help
```

## tm git why checkpoint list

```text
List checkpoints in the current repo's scope

Usage: tm git why checkpoint list [OPTIONS]

Options:
      --json  Emit the list as JSON
  -h, --help  Print help
```

## tm git why commit

```text
Explain why a commit exists — the session(s)/prompt behind it

Usage: tm git why commit [OPTIONS] <COMMIT>

Arguments:
  <COMMIT>  Commit-ish (sha, HEAD, tag, …)

Options:
      --repo <PATH>  Repository to resolve the commit in (default: current directory)
      --json         Emit the attribution as JSON
  -h, --help         Print help
```

## tm git why commits

```text
List commits attributed to a session

Usage: tm git why commits [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
  -n, --limit <LIMIT>  Maximum number of attributed commits to show [default: 50]
      --json           Emit the commit links as JSON
  -h, --help           Print help
```

## tm git why line

```text
Trace a source line (path:line) to the session/prompt that wrote it

Usage: tm git why line [OPTIONS] <PATH:LINE>

Arguments:
  <PATH:LINE>  Source location, e.g. src/lib.rs:42

Options:
      --json  Emit the attribution as JSON
  -h, --help  Print help
```

## tm git why session

```text
Trace what a session was asked to do — its launch/relay instruction + the human turn behind it

Usage: tm git why session [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
  -n, --recent <N>  Also show the N most recent human turns (the CURRENT mandate, not just genesis; 0 to omit) [default: 3]
      --json        Emit the origin as JSON
  -h, --help        Print help
```

## tm git worktree

```text
Create, list, remove, and prune managed worktrees

Usage: tm git worktree <COMMAND>

Commands:
  add               Create a managed worktree under the machine root (default: ~/.worktrees)
  adopt             Attach this authenticated session to an existing linked worktree
  dependency-write  Run dependency writes under the existing exclusive setup owner lock
  list              List managed worktrees for this project
  prune             Apply the daemon sweep rules (dry-run unless --apply)
  release           Release only this authenticated session's attachment, preserving the worktree and other owners
  remove            Release a worktree: removed when clean and published, snapshotted when not, kept while held (hand-made trees too)
  setup-status      Observe managed root setup readiness without starting setup
  setup-wait        Wait on one exact setup attempt using events, without running setup
  help              Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm git worktree add

```text
Create a managed worktree under the machine root (default: ~/.worktrees)

Usage: tm git worktree add [OPTIONS] <SLUG>

Arguments:
  <SLUG>

Options:
      --project <PATH>  Project checkout (default: current directory)
      --base <REF>      Base commit (defaults to the configured branch, or origin/main with origin and HEAD without it)
      --branch <NAME>   Branch to create (default: tm/<slug>)
      --detach          Detach HEAD instead of creating a branch
      --root <PATH>     Managed root for this invocation (default: the machine worktree root)
      --no-hydrate      Create a new checkout without copying ignored paths or running worktree.setup
      --json            Print path and ids as JSON
  -h, --help            Print help
```

## tm git worktree adopt

```text
Attach this authenticated session to an existing linked worktree

Usage: tm git worktree adopt [OPTIONS] <PATH_OR_ID>

Arguments:
  <PATH_OR_ID>

Options:
      --machine <MACHINE>
      --json
  -h, --help               Print help
```

## tm git worktree dependency-write

```text
Run dependency writes under the existing exclusive setup owner lock

Usage: tm git worktree dependency-write [OPTIONS] --worktree-id <WORKTREE_ID> <PATH> -- <COMMAND>...

Arguments:
  <PATH>
  <COMMAND>...

Options:
      --worktree-id <WORKTREE_ID>
      --generation <GENERATION>    Expected setup generation; omit only for a null generation
  -h, --help                       Print help
```

## tm git worktree list

```text
List managed worktrees for this project

Usage: tm git worktree list [OPTIONS]

Options:
      --project <PATH>
      --all             Include archived worktrees
      --json
  -h, --help            Print help
```

## tm git worktree prune

```text
Apply the daemon sweep rules (dry-run unless --apply)

Usage: tm git worktree prune [OPTIONS]

Options:
      --entry <PATH>           Drain only this exact v2 .archive/.trash entry, without sweeping worktrees or compacting other entries
      --all                    Also evaluate unmanaged trees (with --apply, remove those proven clean and published; dirty ones are snapshotted first, after their grace)
      --apply                  Perform removals instead of printing the plan
      --budget-secs <SECONDS>  Bound the entire pass, including discovery and apply (default: 120); later runs resume unfinished work
      --scheduled <SCHEDULED>  Run as a background pass that yields to quiet windows and retry timers: discover queues a fresh sweep, resume only continues queued work [possible values: discover, resume]
      --drain-width <N>        Retired entries to delete concurrently [default: 1]
      --json
  -h, --help                   Print help
```

## tm git worktree release

```text
Release only this authenticated session's attachment, preserving the worktree and other owners

Usage: tm git worktree release [OPTIONS] <PATH_OR_ID>

Arguments:
  <PATH_OR_ID>

Options:
      --machine <MACHINE>
      --json
  -h, --help               Print help
```

## tm git worktree remove

```text
Release a worktree: removed when clean and published, snapshotted when not, kept while held (hand-made trees too)

Usage: tm git worktree remove [OPTIONS] <PATH_OR_ID>

Arguments:
  <PATH_OR_ID>

Options:
      --machine <MACHINE>
      --json
  -h, --help               Print help
```

## tm git worktree setup-status

```text
Observe managed root setup readiness without starting setup

Usage: tm git worktree setup-status [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
      --json
  -h, --help  Print help
```

## tm git worktree setup-wait

```text
Wait on one exact setup attempt using events, without running setup

Usage: tm git worktree setup-wait [OPTIONS] --worktree-id <WORKTREE_ID> --generation <GENERATION> <PATH>

Arguments:
  <PATH>

Options:
      --worktree-id <WORKTREE_ID>
      --generation <GENERATION>
      --json
      --released                   Wait for this owner to release its lock instead of root readiness
  -h, --help                       Print help
```

---
title: Troubleshooting
description: Fast diagnostics and fixes for daemon, wrapper, account, mail, disk and connection issues.
order: 90
---

Start with `tm setup check`. It checks the daemon service, whether the CLI and daemon versions match, free disk, config syntax, the daemon port, phone pairing, provider logins and shell wrappers, and prints the fix for each failure. Running `tm setup` again repairs a partial install.

## The daemon is not running or runs an old version

```sh
tm daemon status
tm daemon logs -f
```

`tm daemon status` shows whether the background service is loaded and responding. If it is stopped, run `tm daemon install`. A new build from source does not replace the running daemon until you run `tm daemon install`, or `tm daemon restart` if the installed binary is already new.

## `claude` or `codex` does not start a Team Machine session

Open a new shell after running `tm setup shell`, then check which binary resolves:

```sh
which claude
```

It should point inside `~/.team-machine/bin`. If it points at the provider's own binary, run `tm setup shell --yes` again. `TM_NO_WRAP=1 claude` skips the wrapper on purpose.

## A provider asks you to sign in

Sign in on the machine that runs the session. For named accounts, run:

```sh
tm account login <provider> <account>
tm account status --refresh
```

`tm account status --refresh` checks each account live and shows sign-in state, 5-hour and weekly quota, rate limits and reset times.

## A launch is refused for an account

Automatic launches (from task slots, the daemon or other agents) skip accounts that are paused, signed out or out of quota. `tm account status` shows which, and `tm account unpause <provider> <account>` turns a paused login back on.

Launches you start yourself from the terminal, phone or desktop are never refused for account state. They use the account you picked, or the best one if you picked none, even when it is paused or near its limit.

## The phone cannot connect

1. Run `tm daemon status` and confirm the daemon is running.
2. Run `tm app connect --setup` (or `tm app connect`) and scan the new QR code.
3. Confirm the phone and daemon share a network, or configure remote access with [reach your phone away from home](/guides/reach-your-phone-away-from-home).
4. Read phone-side connection diagnostics on the paired host in `~/.team-machine/logs/device-logs/<device>.jsonl`.

## A launch or worktree is refused for disk space

The error names the volume, its free space and the floor. Free some space, launch on another machine with `--machine`, see what is using space with `tm machine disk report`, or list removable worktrees with `tm git worktree prune`.

## `tm run` says no machine can take the launch

`tm run machine-capacity explain=true` shows why each machine was skipped: load, free cores, memory, disk or hardware labels. `tm run --here` runs on the current machine.

## A session looks stuck or has queued mail

```sh
tm show record <session>               # state, PID, harness and log paths
tm show tail <session> -f              # live output stream
tm show turns <session>                # whether it is awaiting an answer
tm show mail <session>                 # pending or undeliverable mailbox items
tm session inbox list --unread
```

To deliver an agent's throttled mail now:

```sh
tm session inbox throttle <session> --flush
```

If a session is stuck on a terminal menu, send keys or an answer:

```sh
tm session input key <session> down enter
tm session answer <session> --option-index 0
```

## A `tm share --question` answer was cut off

Answers are stored, so a truncated terminal or an inbox row that aged out loses nothing. Fetch the full answer by question ID (`i-...`) or share ID (`share-...`):

```sh
tm share show <id>
tm session inbox show <id>
```

## A command or flag does not match an older doc

Run `tm <command> --help`. The [CLI reference](/reference/cli) pages are generated from the same help text.

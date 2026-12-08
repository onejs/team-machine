---
title: Machines
description: Pair Macs, Linux builders and CI hosts into one fleet, then place work by capacity, run shell commands remotely and schedule heavy builds.
order: 3
---

A machine is any Mac or Linux host running the Team Machine daemon. Each machine keeps a stable ID, signing key and readable label under `~/.team-machine`.

With one machine, Team Machine runs your local sessions and serves your phone and browser. Pair a second Mac or a Linux server and all of them share one session list, task board and share catalogue.

```sh
tm machine list                # every paired machine and online status
tm machine show                # this machine's identity record
tm machine set --label desk    # rename this machine
tm run machine-capacity            # idle cores and launch seats
tm run machine-capacity explain=true  # why placement accepted or skipped each machine
tm machine disk report         # inspect disk pressure and cache usage
```

## Choosing where work runs

Let Team Machine place work, or name a machine when the hardware matters, such as a Mac with Xcode simulators or a 64-core Linux server:

```sh
tm run --group lg "fix the sync race"   # automatic placement by live capacity
tm run claude --machine desk            # pin a specific machine
tm run claude --here                    # force the current machine
tm run --machine desk --wait -- bun test
```

- Automatic placement looks at live CPU load, 5-minute idle headroom, free memory, free disk and machine labels, and picks the least busy machine that fits.
- `tm run --machine desk --wait -- <cmd>` runs one command on another machine and streams its output back to your terminal.
- `tm session respawn <session> --resume --machine desk` moves an idle, detached session to another machine. It recreates the managed Git worktree with its staged, unstaged and untracked files, keeps its ID and parent, and preserves the provider's warm prompt cache when the account and harness version match. `--tree` moves its children as well.

## Run shell commands on another machine

An agent can stay on your Mac (keeping its provider login and local editor context) while its shell commands run on a faster Linux builder. Pass `--execution-target <host>` on `tm run`, or switch a live session with `tm session shell <host>`, and every command runs on that host against a synced worktree. Switch back anytime with `tm session shell local`.

## Heavy and quiet execution windows

Parallel Cargo builds, Xcode archives and benchmarks can overload any machine. Execution windows schedule heavy jobs across sessions:

```sh
tm run --window heavy -- cargo test          # queue behind other heavy builds
tm run --window quiet --max 60s -- bun bench # pause background load for clean profiling
```

- A heavy window admits a build or test suite only when live memory and CPU reservations allow it, so the machine stays responsive. Narrow probes skip the queue.
- A quiet window drains running heavy builds, backgrounds owned maintenance work and pauses configured noisy processes so benchmarks, frame captures and profiling runs get a clean machine.

To pair your next computer, follow [add a second machine](/guides/add-a-second-machine). For placement policy tuning, see [load and placement](/advanced/load-and-placement).

---
title: Machines
description: Pair Macs, Linux builders and CI hosts into one fleet with capacity-aware placement, remote shells and execution windows.
order: 3
---

A machine is any Mac or Linux host running the Team Machine daemon. Each machine keeps a stable ID, signing key and readable label under `~/.team-machine`.

With one machine, Team Machine runs your local sessions and serves your phone and browser. Pair a second Mac or a Linux server and all of them share one session list, task board and share catalog.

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
- `tm session respawn <session> --resume --machine desk` moves an idle, detached session to another machine. It keeps its ID and parent, and its prompt cache too when the provider version and account match. `--tree` moves its children as well.

## Separating reasoning from execution (`--execution-target`)

An agent's shell commands can run on a different machine from the agent. Pass `--execution-target <host>` on `tm run`, or switch a live session with `tm session shell <host>`, and every command goes through a remote shell hook on that host. A lead on a laptop can then build and test on a fast Linux machine.

## Heavy and quiet execution windows

Three Cargo builds, an Xcode archive and a benchmark at once will overload any machine. Execution windows schedule heavy jobs across sessions:

```sh
tm run --window heavy -- cargo test          # queue behind other heavy builds
tm run --window quiet --max 60s -- bun bench # pause background load for clean profiling
```

- A heavy window admits a build or test suite only when live memory and CPU reservations allow it, so the machine stays responsive. Narrow probes skip the queue.
- A quiet window keeps a benchmark, frame capture or profiling run alone on the machine by backgrounding owned low-priority jobs until it ends.

To pair your next computer, follow [add a second machine](/guides/add-a-second-machine). For placement policy tuning, see [load and placement](/advanced/load-and-placement).

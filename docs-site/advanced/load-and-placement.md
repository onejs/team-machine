---
title: Load and placement
description: Keep every machine fast with live capacity placement, multi-account headroom scoring, heavy/quiet execution windows and the CPU governor.
order: 1
---

With one machine and one account you can skip this page. With tens of agents on several computers, builds compete with live chats, one account runs out of 5-hour quota while another goes unused, and background work skews benchmarks. This page covers how Team Machine handles placement, account choice, execution windows and CPU priority.

## Session placement

Without `--machine`, `tm run` asks the coordinator for the best machine. Placement weighs live CPU load, 5-minute idle headroom, free memory, free disk, whether the checkout exists there, hardware requirements and account availability. A machine below its idle floor, low on disk or under critical memory pressure is skipped. If the coordinator cannot be reached, the launch fails with an error instead of guessing from stale state. Pass `--here` or `--machine <label>` to choose yourself.

```sh
tm run machine-capacity            # idle cores and open seats per host
tm run machine-capacity explain=true  # why each machine was skipped
tm machine policy              # resolved placement rules, disk floors and window caps
```

## Account routing

An automatic launch without `--account` scores the signed-in, unpaused accounts. The shipped rule weighs live 5-hour quota, weekly headroom and active seats, so bursts spread across logins. `--account <name>` picks one login. Launches you start yourself are never blocked by account state. See [providers, accounts and runners](/concepts/providers-accounts-profiles).

## Heavy and quiet execution windows

Parallel Cargo builds, Xcode archives and test suites can pin a machine until every session on it stalls. Execution windows let builds and benchmarks take turns:

```sh
tm run --window heavy --wait -- bun test          # wait for a heavy slot, then run
tm run --machine desk --wait -- bun test          # run remotely and stream output
tm run --window quiet --max 60s -- <command>      # exclusive quiet window for profiling
```

- **Heavy windows** admit CPU- and memory-heavy jobs based on live capacity. A refused heavy window exits `75` immediately unless you pass `--wait` (bounded by `--wait-timeout`).
- **Idle lending** (`idle_heavy_lend_ms`): when a running heavy job goes idle, a waiting one can borrow its capacity.
- **Narrow grants** (`narrow_grants_per_slot`): small probes and focused checks share a heavy slot instead of queueing behind full builds.
- **Quiet windows** let running heavy jobs finish, wait for other CPU activity to settle, background owned maintenance work, and can pause noisy system processes (`quiet_pause_processes`). `--max` caps how long the window holds the machine.

## Machine pools

Put similar machines in a pool so they share placement and window rules. A machine can still override single values. In `fleet.ts`:

```ts
settings: {
  machine_pools: {
    profiling: {
      placement: 'explicit', // agents land here only with --machine or --pool
      heavy_windows: 0,      // builds are refused at once, even with --wait
      quiet_max_ms: 120000,
    },
  },
  machines: { 'laptop-1': { pool: 'profiling' } },
},
```

`tm run --pool profiling --window quiet -- <command>` picks the first free machine in the pool.

## The CPU governor and per-runner QoS clamps

```sh
tm machine load
```

`tm machine load` shows the machine's load, the processes the governor has lowered in priority, and its recent actions. The governor is off until you enable it in `fleet.ts` settings. Once on, it keeps runaway builds from starving the daemon and live chats.

On macOS a runner can set `cpu_clamp: utility` or `cpu_clamp: background` (`taskpolicy -c`). A harness that uses CPU while idle then stays on efficiency cores and leaves performance cores for builds and the UI.

Placement, account scoring, window admission and the governor are rules in your tree: `rules/placement.ts`, `rules/account.ts`, `rules/window.ts` and `rules/governor.ts`. Add your own file at that path to change one. See [your tree](/concepts/the-tree).

## Disk floors and inventory

```sh
tm machine disk report
tm machine disk refresh
```

`tm machine disk report` reads a cached inventory of worktrees, trash, archives and temporary folders. When free disk is below the machine's floor, new worktrees and heavy jobs refuse to start and name the volume, its free space and the floor.

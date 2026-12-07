---
title: Run builds, simulators and CI without stalling agents
description: Coordinate heavy compiles, quiet benchmarks, CPU clamps and self-hosted CI across your fleet.
order: 13
---

Ten agents on the same machines that compile Rust, build Xcode apps and run CI tests will thrash unless heavy jobs take turns. Team Machine treats compute as a shared fleet resource and admits heavy work against what each machine has free.

## Gate compiles and test suites with heavy windows

Wrap expensive compiles, test runs and simulator boots in `--window heavy`:

```sh
tm run --window heavy --wait -- cargo test
tm run --window heavy --wait -- bun run ios:build
```

- A heavy window admits work against live CPU and memory reservations, so one machine never swamps its active sessions.
- Without `--wait`, a saturated host exits `75` immediately, so a wrapper script can send the build to another machine.
- Narrow checks can share a heavy slot (`windows.narrow_grants_per_slot`) instead of queuing behind full builds. `windows.idle_heavy_lend_ms` lends the slot of a held heavy job that has gone quiet.

## Reserve clean hardware for benchmarks and frame captures

For timing or frame-drop measurements, request a quiet window:

```sh
tm run --window quiet --max 60s -- bun run bench
```

A quiet window waits until heavy builds drain and other CPU load settles, and it backgrounds owned maintenance jobs. It also stops the user processes listed in `windows.quiet_pause_processes` while the measurement runs. To keep builds off a profiling machine entirely, put it in a machine pool with `heavy_windows: 0`. See [load and placement](/advanced/load-and-placement).

## Offload builds to faster machines

Check live capacity across the fleet and run builds where cores are free:

```sh
tm run machine-capacity
tm run --machine linux-builder --wait -- cargo check --workspace
```

For a session that needs Linux builds every turn, launch it with `--execution-target linux-builder`. Its shell commands then run remotely.

## Keep the host responsive

- Set `load_governor.enabled` in your fleet settings and read its decisions with `tm machine load`. The governor clamps runaway background processes.
- Set `cpu_clamp: utility` or `cpu_clamp: background` on a macOS provider in `fleet.ts` to keep a CPU-hungry harness on the efficiency cores.
- Set `session.agent_nice` on a hub machine that serves your phone app and federation links, so agent compiles yield CPU to the daemon.

## Self-hosted CI

The daemon runs on Linux and macOS (including in [Docker](/getting-started/docker)), so the machines that run your agents can also run self-hosted CI jobs under the same heavy windows. When a CI runner holds a slot outside Team Machine, `windows.ancestor_probes` tells the gate that a job already runs under it. The shipped `git-maintenance`, `resource-sweep` and `disk-storage-sweep` schedules handle cleanup and disk floors. See the [config reference](/reference/config).

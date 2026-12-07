---
title: "tm machine"
description: "Inspect or rename this machine's stable identity"
order: 10
---

```text
Inspect or rename this machine's stable identity

Usage: tm machine <COMMAND>

Commands:
  artifacts  Inspect artifact manifests and run manual rclone sync
  disk       Read the cached local disk inventory or request a bounded background refresh
  grant      Inspect or hand back the window grant the calling command runs under
  list       List this machine and all known machines
  load       Show host load and governor status, reniced processes, and recent actions
  network    Connect and manage machines
  place      Print where movable heavy work starts soonest: `local` while this machine admits it now, else the fleet machine with the most idle cores above its heavy floor; exit 75 when none admits it now. Every caller that places work (tm run, bun remote, CI) reads this one admission model: CPU idle over the heavy floor, held core reservations plus the cores queued requests ask for, memory pressure, the free-disk floor and heavy window slots
  policy     Print the resolved machine policy: placement class, idle and disk floors, session, heavy-window and simulator caps
  run        Run a named script from scripts/machine (bootstrap-machine, ...) here, on --machine, or on --all; no name lists them
  set        Rename this machine or choose its preferred session prefix
  show       Print this machine's identity record
  status     Show harness versions and account sign-ins by machine
  windows    List windows held and waiting on this machine, or a summary per machine
  help       Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm machine artifacts

```text
Inspect artifact manifests and run manual rclone sync

Usage: tm machine artifacts <COMMAND>

Commands:
  backfill       Backfill historical session artifacts with bounded parallelism [aliases: sync-all]
  destinations   List configured rclone destinations after config/profile layering
  index-history  Index the stored compact agent history so `tm search --archive` can query it
  narrow         Stop future remote copies of a session's artifacts, live or exited
  show           Print a session's manifest, effective config, and artifact paths
  status         Report local artifact existence and the last sync attempt per artifact
  sync           Sync a session's artifacts to a configured rclone destination
  help           Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm machine artifacts backfill

```text
Backfill historical session artifacts with bounded parallelism

Usage: tm machine artifacts backfill [OPTIONS]

Options:
      --destination <NAME>      Destination to sync to (default: configured default_destination)
      --kind <KIND>             Artifact class to include; repeatable. Default: transformed, summaries, provider_raw
      --concurrency <N>         Parallel sessions to sync (default 4, max 6) [default: 4]
      --force                   Retry artifacts already marked successfully synced to the same remote path
      --dry-run                 Print planned work without invoking rclone
      --scope <SCOPE>           Limit the backfill to one scope (default: all scopes)
      --history                 Write compact redacted conversation history to the retention destination instead of ordinary artifact copies; ignores --kind and --destination
      --legacy-source <REMOTE>  Compact the legacy artifact bucket at this rclone path instead of local sessions; raises the concurrency limit to 32
      --delete-legacy           After a session's compact history is stored and read back, delete its legacy raw and log objects when the history carries the provider's own prose; other sessions stay untouched
  -h, --help                    Print help
```

## tm machine artifacts destinations

```text
List configured rclone destinations after config/profile layering

Usage: tm machine artifacts destinations [OPTIONS]

Options:
      --json  Emit the destinations as JSON
  -h, --help  Print help
```

## tm machine artifacts index-history

```text
Index the stored compact agent history so `tm search --archive` can query it

Usage: tm machine artifacts index-history [OPTIONS]

Options:
      --concurrency <N>  Parallel sessions to read (max 32) [default: 8]
      --rebuild          Discard the stored index and index every session again
      --dry-run          Count the sessions that would be indexed without reading them
  -h, --help             Print help
```

## tm machine artifacts narrow

```text
Stop future remote copies of a session's artifacts, live or exited. Applies to the next debounced tick, the final sync, manual sync and backfill. Local files and objects already copied stay as they are. Narrowing is one-way and each call is recorded with its actor and reason. Run it on the machine that hosts the session (`tm run --wait --machine <machine> -- tm machine artifacts narrow ...`).

Usage: tm machine artifacts narrow [OPTIONS] --reason <REASON> <SESSION>

Arguments:
  <SESSION>
          Session id (or `latest`)

Options:
      --kind <KIND>
          Artifact class to stop syncing; repeatable. Default: all of transformed, terminal, provider_raw, summaries

      --reason <REASON>
          Why sync is being narrowed, recorded with the change

  -h, --help
          Print help (see a summary with '-h')
```

## tm machine artifacts show

```text
Print a session's manifest, effective config, and artifact paths

Usage: tm machine artifacts show [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --json  Emit the manifest as JSON
  -h, --help  Print help
```

## tm machine artifacts status

```text
Report local artifact existence and the last sync attempt per artifact

Usage: tm machine artifacts status [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --json  Emit the status as JSON
  -h, --help  Print help
```

## tm machine artifacts sync

```text
Sync a session's artifacts to a configured rclone destination

Usage: tm machine artifacts sync [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --destination <NAME>  Destination to sync to (default: configured default_destination)
      --kind <KIND>         Limit to one artifact class: transformed|terminal|provider_raw|summaries
      --dry-run             Print the planned copies without invoking rclone
  -h, --help                Print help
```

## tm machine disk

```text
Read the cached local disk inventory or request a bounded background refresh

Usage: tm machine disk <COMMAND>

Commands:
  measure  Measure selected roots with bounded, resumable progress
  refresh  Request a bounded background inventory even when the cache is fresh
  report   Read cached inventory and live volume capacity without scanning or refreshing
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm machine disk measure

```text
Measure selected roots with bounded, resumable progress

Usage: tm machine disk measure [OPTIONS] <PATHS>...

Arguments:
  <PATHS>...

Options:
      --seconds <SECONDS>
          Time allowance per root, including worker startup and checkpoint writes [default: 30]
      --total-seconds <TOTAL_SECONDS>
          Total command budget, including child discovery; unvisited roots remain explicitly deferred
      --children
          Measure each immediate child of the supplied roots
      --wait
          Wait for another scoped writer within the same root and total budgets
      --steps-per-second <STEPS_PER_SECOND>
          Pace traversal steps per second with inherited disk I/O priority and lowest CPU priority; metadata scans can slow other agents
  -h, --help
          Print help
```

## tm machine disk refresh

```text
Request a bounded background inventory even when the cache is fresh

Usage: tm machine disk refresh [OPTIONS]

Options:
      --wait  Wait for the background pass and report its success or failure
  -h, --help  Print help
```

## tm machine disk report

```text
Read cached inventory and live volume capacity without scanning or refreshing

Usage: tm machine disk report [OPTIONS]

Options:
      --json
  -h, --help  Print help
```

## tm machine grant

```text
Inspect or hand back the window grant the calling command runs under

Usage: tm machine grant <COMMAND>

Commands:
  enroll   Associate live user-owned workload PIDs with the current quiet grant without transferring cleanup ownership
  release  Release the nearest heavy ancestor admission while its command continues
  show     Report the live window grant this process runs under, verified by kernel ancestry and start identity; exit 1 when none
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm machine grant enroll

```text
Associate live user-owned workload PIDs with the current quiet grant without transferring cleanup ownership

Usage: tm machine grant enroll <PIDS>...

Arguments:
  <PIDS>...

Options:
  -h, --help  Print help
```

## tm machine grant release

```text
Release the nearest heavy ancestor admission while its command continues

Usage: tm machine grant release

Options:
  -h, --help  Print help
```

## tm machine grant show

```text
Report the live window grant this process runs under, verified by kernel ancestry and start identity; exit 1 when none

Usage: tm machine grant show [OPTIONS]

Options:
      --json
  -h, --help  Print help
```

## tm machine list

```text
List this machine and all known machines

Usage: tm machine list [OPTIONS]

Options:
      --json  Emit machines as JSON
  -h, --help  Print help
```

## tm machine load

```text
Show host load and governor status, reniced processes, and recent actions

Usage: tm machine load [OPTIONS]

Options:
      --json             Output machine and governor state as JSON
      --local            Inspect local machine directly without calling daemon
      --memory-pressure  Read only local VM memory pressure
  -h, --help             Print help
```

## tm machine network

```text
Connect and manage machines

Usage: tm machine network <COMMAND>

Commands:
  invite          Coordinator: mint a one-shot pairing token + print the join URL
  join            Participant: join a network via a pairing URL
  kick            Remove a paired machine
  leave           Participant: leave the network
  peers           List paired machines
  restart-daemon  Restart daemons on paired machines
  status          Show this machine's connection status
  update          Update binaries on paired machines and restart their daemons
  help            Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm machine network invite

```text
Coordinator: mint a one-shot pairing token + print the join URL

Usage: tm machine network invite [OPTIONS] --label <NAME>

Options:
      --label <NAME>  Label for the joining machine
      --url <URL>     Coordinator URL embedded in the join link (default: the running daemon's address)
      --no-qr         Suppress the terminal QR code
  -h, --help          Print help
```

## tm machine network join

```text
Participant: join a network via a pairing URL

Usage: tm machine network join [OPTIONS] <PAIR_URL>

Arguments:
  <PAIR_URL>  The `<coordinator-url>/pair/<token>` URL

Options:
      --new-key  Enroll under a fresh encryption key. A kicked machine's old key stays revoked, so it rejoins only this way; re-enroll its relay writer afterward
  -h, --help     Print help
```

## tm machine network kick

```text
Remove a paired machine

Usage: tm machine network kick <MACHINE_ID>

Arguments:
  <MACHINE_ID>  Machine id of the peer to revoke

Options:
  -h, --help  Print help
```

## tm machine network leave

```text
Participant: leave the network

Usage: tm machine network leave

Options:
  -h, --help  Print help
```

## tm machine network peers

```text
List paired machines

Usage: tm machine network peers [OPTIONS]

Options:
      --json  Emit peers as JSON
  -h, --help  Print help
```

## tm machine network restart-daemon

```text
Restart daemons on paired machines

Usage: tm machine network restart-daemon <MACHINE_ID|all>

Arguments:
  <MACHINE_ID|all>  Remote machine id to target, or `all` for every remote machine

Options:
  -h, --help  Print help
```

## tm machine network status

```text
Show this machine's connection status

Usage: tm machine network status [OPTIONS]

Options:
      --json  Emit status as JSON
  -h, --help  Print help
```

## tm machine network update

```text
Update binaries on paired machines and restart their daemons

Usage: tm machine network update <MACHINE_ID|all>

Arguments:
  <MACHINE_ID|all>  Remote machine id to update, or `all` to attempt every remote machine

Options:
  -h, --help  Print help
```

## tm machine place

```text
Print where movable heavy work starts soonest: `local` while this machine admits it now, else the fleet machine with the most idle cores above its heavy floor; exit 75 when none admits it now. Every caller that places work (tm run, bun remote, CI) reads this one admission model: CPU idle over the heavy floor, held core reservations plus the cores queued requests ask for, memory pressure, the free-disk floor and heavy window slots

Usage: tm machine place [OPTIONS]

Options:
      --max <DURATION>
          Execution lease to check against quiet limits or timing-host lending limits
      --cores <CORES>
          Idle cores above the heavy floor the job needs [default: 0]
      --gpu
          Only machines with a hardware GPU under half busy (the Macs)
      --min-os <VERSION>
          Only machines running at least this numeric OS version (e.g. 27.0)
      --min-free-disk-gib <MIN_FREE_DISK_GIB>
          Minimum free disk GiB the job requires [default: 0]
      --min-home-free-disk-gib <MIN_HOME_FREE_DISK_GIB>
          Minimum free disk GiB the job requires on the HOME volume [default: 0]
      --tree <PATH>
          Tree the job writes to; this machine also needs the disk floor free on its volume
      --machine <MACHINE>
          Judge only this machine (label): exit 0 and print its label when it admits the work now, else exit 75 with its reason
      --pool <POOL>
          Restrict candidates to machines in this configured machine pool
      --window <WINDOW>
          Window kind to place (heavy or quiet; default: heavy) [possible values: heavy, quiet]
      --wait
          Instead of exiting 75, recheck every few seconds until the verdict admits, so `tm wait --exec 'tm machine place --machine desk --wait --timeout 40m'` wakes exactly when admission would take heavy work
      --timeout <DURATION>
          With --wait: give up and exit 75 after this long
      --json
          Emit every machine with its verdict as JSON
  -h, --help
          Print help
```

## tm machine policy

```text
Print the resolved machine policy: placement class, idle and disk floors, session, heavy-window and simulator caps

Usage: tm machine policy [OPTIONS]

Options:
      --machine <MACHINE>  Machine label or id (default: this machine)
      --all                Every known machine
      --json               Emit JSON
  -h, --help               Print help
```

## tm machine run

```text
Run a named script from scripts/machine (bootstrap-machine, ...) here, on --machine, or on --all; no name lists them

Usage: tm machine run [OPTIONS] [SCRIPT] [-- <ARGS>...]

Arguments:
  [SCRIPT]   Script name without .sh (omit to list scripts)
  [ARGS]...  Arguments for the script, after --

Options:
      --machine <MACHINE>  Machine label or id (default: this machine)
      --all                This machine, then every online peer, one at a time
  -h, --help               Print help
```

## tm machine set

```text
Rename this machine or choose its preferred session prefix

Usage: tm machine set [OPTIONS]

Options:
      --label <NAME>              New machine label
      --session-prefix <LETTERS>  Permanent letters-only session prefix; allowed only before the first compact id
  -h, --help                      Print help
```

## tm machine show

```text
Print this machine's identity record

Usage: tm machine show [OPTIONS]

Options:
      --json  Emit the record as JSON
  -h, --help  Print help
```

## tm machine status

```text
Show harness versions and account sign-ins by machine

Usage: tm machine status [OPTIONS]

Options:
      --json  Emit machines as JSON
  -h, --help  Print help
```

## tm machine windows

```text
List windows held and waiting on this machine, or a summary per machine

Usage: tm machine windows [OPTIONS]

Options:
      --all   One summary line per fleet machine
      --json  Emit JSON
  -h, --help  Print help
```

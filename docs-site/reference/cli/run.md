---
title: "tm run"
description: "Launch an agent session or run a job [aliases: r]"
order: 12
---

```text
Launch an agent session or run a job.

Choose a runner or group with the positional target, --model, --group, --runner, or --who, choose a profile with --profile, and target another host with --machine. Pass an explicit command after --.

Interactive launches without --prompt attach your terminal; --prompt, --quiet, or --wait stay detached and print the session id. Bare `tm run` opens an interactive launcher at a terminal (or lists configured runners when piped), and `tm run sh` starts a shell session.

Run a job on another machine with `tm run --wait --machine <host> -- <command>`. Use `--window heavy`, `--window narrow`, or `--window quiet` for admission.

Usage: tm run [OPTIONS] [TARGET]... [-- [COMMAND]...]

Arguments:
  [TARGET]...
          Configured runner or group, with optional machine prefix and trailing prompt words

  [COMMAND]...
          Command and arguments after --

Options:
  -m, --model <MODEL>
          Model to run, with the runner or group supplying defaults

  -e, --effort <EFFORT>
          Effort level (`light`, `standard`, `hard`, `max`) or runner-specific value (e.g. `low`, `medium`, `high`)

      --group <GROUP>
          Configured runner group (fallback when combined with --runner)

      --runner <RUNNER>
          Configured runner or model and effort (tried first when combined with --group)

      --profile <PROFILE>
          Profile to run as: its prompt and permissions (default: the built-in default profile)

  -p, --prompt <TEXT>
          Initial prompt sent once the session is ready (or terminal input for shells)

      --cwd <PATH>
          Working directory for the new session

  -w, --worktree <SLUG>
          Create or reuse a managed git worktree (`<project>-<slug>`) for this session

  -s, --slug <SLUG>
          Set and pin the session slug (title and handle, e.g. `port-legacy-tests`)

      --task <TASK_ID>
          Claim this task for the session and include its context in the first prompt

      --dry-run
          Print the resolved launch plan without launching

      --json
          Emit output as JSON (dry-run plan or detached launch receipt)

  -h, --help
          Print help (see a summary with '-h')

Multi-Machine & Accounts:
      --machine <MACHINE>
          Launch on another machine by id, label, or hostname

      --here
          Launch on this machine regardless of placement policy

      --pool <POOL>
          Choose a free machine from this configured machine pool

      --execution-target <TARGET>
          Configured shell execution target; the agent stays on its launch machine

      --who <SELECTOR>
          Try these groups or models with effort in order (repeat or comma-separate)

      --account <ACCOUNT>
          Account selector: active, project, or a configured account name

      --account-strategy <STRATEGY>
          Account routing strategy: fixed, preferred_then_fallback, round_robin, least_used, manual

      --account-pool <A,B>
          Ordered fallback/load-balancing account pool for the selected provider

Jobs & Windows:
      --wait
          Wait for the command or session to complete and print its output

      --wait-timeout <DURATION>
          Maximum duration to wait when --wait is enabled (e.g. 30s, 5m)

      --quiet
          Print only the session id (or launch token for a detached --worktree launch)

      --window <WINDOW>
          Admission window for a command job (heavy, narrow, or quiet)

          [possible values: heavy, narrow, quiet]

      --cores <N>
          CPU cores required for the command job

      --max <DURATION>
          Maximum duration for the admitted command (e.g. 60s)

      --prepare <COMMAND>
          Shell command to run under narrow admission before queuing the main job

      --kind <KIND>
          Job kind declared in .team-machine/execution.json

      --min-os <VERSION>
          Minimum numeric OS version required when selecting a host from --pool (e.g. 27.0)

      --param <KEY=VALUE>
          Additional job or admission parameter (repeatable)

      --stdin
          Wait for piped stdin to reach EOF and forward it to the job

Advanced:
      --permissions <PERMISSION_SET>
          Permission set for the session, or an explicit narrowing of --profile

      --compact-at <TOKENS>
          Auto-compaction limit in tokens; overrides agent, runner, and global defaults

      --parent-id <SESSION>
          Explicit parent session; ending it cascades to this launched session

      --option <KEY=VALUE>
          Structured option exposed by the selected runner (repeatable)

      --avoid <TAG>
          Skip models with this catalog tag when a group picks a runner (e.g. `slow`)

      --private
          Treat this launch as private work (refuses contributor models)

      --contributor
          Allow contributor models on an on-request repository for this launch

      --no-sidecars
          Keep sidecar scripts away from this session

      --no-finish-notice
          Suppress routine finish notices to the parent

      --no-hydrate
          Create a new --worktree without ignored-file hydration or setup commands

      --in-place
          Stay in the current checkout even when worktree.default_for_run is set

      --artifact-profile <NAME>
          Artifact config profile for this session

      --artifact-destination <NAME>
          Artifact rclone destination for this session

      --artifact-capture-provider-raw
          Capture provider-native raw session files when available

      --artifact-sync-transformed <MODE>
          Sync mode for transformed events: off|final|debounced

      --artifact-sync-terminal <MODE>
          Sync mode for terminal logs: off|final|debounced

      --artifact-sync-provider-raw <MODE>
          Sync mode for provider raw files: off|final|debounced

      --artifact-sync-summaries <MODE>
          Sync mode for summaries: off|final|debounced
```

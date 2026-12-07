---
title: "tm workflow"
description: "List, validate, or run configured workflows"
order: 22
---

```text
List, validate, or run configured workflows

Usage: tm workflow <COMMAND>

Commands:
  list       List workflows effective for a repository
  schedules  List schedules or run one now
  show       Show one effective workflow definition
  stop       Stop a workflow run: cancel it (no future spawns) and stop its workers. `tm stop <run>` does the same.
  validate   Validate workflows effective for a repository
  help       Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm workflow list

```text
List workflows effective for a repository

Usage: tm workflow list [OPTIONS]

Options:
      --cwd <PATH>  Repository path (default: cwd)
      --json
  -h, --help        Print help
```

## tm workflow schedules

```text
List schedules or run one now

Usage: tm workflow schedules <COMMAND>

Commands:
  list  List when schedules last ran and when they run next
  run   Run one schedule now
  help  Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm workflow schedules list

```text
List when schedules last ran and when they run next

Usage: tm workflow schedules list [OPTIONS]

Options:
      --json  Emit JSON
  -h, --help  Print help
```

## tm workflow schedules run

```text
Run one schedule now

Usage: tm workflow schedules run <ID>

Arguments:
  <ID>  Scheduled command id from the config

Options:
  -h, --help  Print help
```

## tm workflow show

```text
Show one effective workflow definition

Usage: tm workflow show [OPTIONS] <WORKFLOW>

Arguments:
  <WORKFLOW>

Options:
      --cwd <PATH>  Repository path (default: cwd)
      --json
  -h, --help        Print help
```

## tm workflow stop

```text
Stop a workflow run: cancel it (no future spawns) and stop its workers. `tm stop <run>` does the same.

Usage: tm workflow stop [OPTIONS] <RUN>

Arguments:
  <RUN>  Workflow run id (wr-...)

Options:
      --json
  -h, --help  Print help
```

## tm workflow validate

```text
Validate workflows effective for a repository

Usage: tm workflow validate [OPTIONS]

Options:
      --cwd <PATH>  Repository path (default: cwd)
      --json
  -h, --help        Print help
```

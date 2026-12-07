---
title: "tm profile"
description: "List, inspect, edit, and control profiles"
order: 11
---

```text
List, inspect, edit, and control profiles

Usage: tm profile <COMMAND>

Commands:
  adopt    Bind a live session to a manual network profile without replacing it
  edit     Open the agent's agent.ts in $VISUAL/$EDITOR
  list     List profiles and their runtime status
  path     Print the path of the agent's agent.ts
  restart  Stop the profile, then start it again
  show     Print a profile
  start    Record running and start the profile now
  status   Show a profile's desired state and live sessions
  stop     Record stopped and stop the profile's live sessions
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm profile adopt

```text
Bind a live session to a manual network profile without replacing it

Usage: tm profile adopt [OPTIONS] <NAME> <SESSION>

Arguments:
  <NAME>
  <SESSION>

Options:
      --json  Emit the adoption receipt as JSON
  -h, --help  Print help
```

## tm profile edit

```text
Open the agent's agent.ts in $VISUAL/$EDITOR

Usage: tm profile edit [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --cwd <PATH>  Repository context (default: cwd)
      --global      Edit ~/.team-machine/config/agents instead of the project
  -h, --help        Print help
```

## tm profile list

```text
List profiles and their runtime status

Usage: tm profile list [OPTIONS]

Options:
      --cwd <PATH>  Repository context (default: cwd)
      --json        Emit as JSON
  -h, --help        Print help
```

## tm profile path

```text
Print the path of the agent's agent.ts

Usage: tm profile path [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --cwd <PATH>  Repository context (default: cwd)
      --global      Use ~/.team-machine/config/agents instead of the project
  -h, --help        Print help
```

## tm profile restart

```text
Stop the profile, then start it again

Usage: tm profile restart [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --cwd <PATH>  Repository context (default: cwd)
  -h, --help        Print help
```

## tm profile show

```text
Print a profile

Usage: tm profile show [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --cwd <PATH>  Repository context (default: cwd)
      --json        Emit the public profile record as JSON
  -h, --help        Print help
```

## tm profile start

```text
Record running and start the profile now

Usage: tm profile start [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --cwd <PATH>  Repository context (default: cwd)
  -h, --help        Print help
```

## tm profile status

```text
Show a profile's desired state and live sessions

Usage: tm profile status [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --cwd <PATH>  Repository context (default: cwd)
      --json        Emit as JSON
  -h, --help        Print help
```

## tm profile stop

```text
Record stopped and stop the profile's live sessions

Usage: tm profile stop [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --cwd <PATH>  Repository context (default: cwd)
  -h, --help        Print help
```

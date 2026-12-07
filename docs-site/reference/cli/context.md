---
title: "tm context"
description: "Manage synced context and local configuration"
order: 5
---

```text
Manage synced context and local configuration

Usage: tm context <COMMAND>

Commands:
  accept     Accept and apply a proposed edit into the context repository
  adopt      Adopt a managed edit locally or pull one from a peer into the writer repository
  apply      Apply the validated local snapshot to all configured targets
  authority  Transfer the single automatic-writer authority
  check      Validate local configuration and the synced context repository
  deploy     Build and apply an immutable authenticated snapshot
  diff       Show exact local differences for managed files
  edit       Edit global settings in $VISUAL or $EDITOR
  explain    Show an effective value and its source
  get        Read a value from the global settings file
  history    Show context Git history for a configuration file
  hooks      Inspect and test event hooks
  import     Merge a YAML or JSON preferences file into this machine's settings.json
  pause      Pause live context deploys and notices until resumed
  plan       Show the validated create, update, conflict, and removal plan
  proposals  List received peer proposals on the context writer
  propose    Write a preserved peer edit proposal and deliver it to the writer
  publish    Validate, commit, and fast-forward-only publish the writer checkout
  reject     Reject and delete a proposed edit on the context writer
  restore    Restore a managed file from applied or desired bytes
  resume     Resume live context deploys and notices
  schema     Print the configuration JSON Schema
  set        Set a global setting from a YAML value
  skill      Stage project Agent Skills into the global context repository
  status     Report source, desired, applied, and managed-target state
  update     Explicitly fast-forward a clean checkout to remote main
  help       Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm context accept

```text
Accept and apply a proposed edit into the context repository

Usage: tm context accept [OPTIONS] <ID>

Arguments:
  <ID>

Options:
      --force  Accept even if the writer source moved since the base commit
  -h, --help   Print help
```

## tm context adopt

```text
Adopt a managed edit locally or pull one from a peer into the writer repository

Usage: tm context adopt [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
      --machine <MACHINE_ID>
      --recent                adopt only a peer edit under a day old whose writer source has not moved; otherwise keep it as a proposal for review and exit 3
  -h, --help                  Print help
```

## tm context apply

```text
Apply the validated local snapshot to all configured targets

Usage: tm context apply [OPTIONS]

Options:
      --sets <SETS>  Select comma-separated context sets. Pass an empty string to deselect all sets
  -h, --help         Print help
```

## tm context authority

```text
Transfer the single automatic-writer authority

Usage: tm context authority <COMMAND>

Commands:
  transfer  Set the writer machine id in context.toml
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm context authority transfer

```text
Set the writer machine id in context.toml

Usage: tm context authority transfer --to <MACHINE_ID>

Options:
      --to <MACHINE_ID>
  -h, --help             Print help
```

## tm context check

```text
Validate local configuration and the synced context repository

Usage: tm context check [OPTIONS]

Options:
      --cwd <PATH>  Repository path (default: cwd)
      --json
  -h, --help        Print help
```

## tm context deploy

```text
Build and apply an immutable authenticated snapshot

Usage: tm context deploy [OPTIONS]

Options:
      --machine <MACHINE_ID>

      --all

      --commit <COMMIT>
          Redeploy an exact previously stored content-addressed snapshot
      --overwrite-target <TARGET_ID/RELATIVE_PATH>
          Replace a drifted or unowned destination or retire a runner shadow whose bytes match --reviewed-sha256; repeat to review several paths in one deploy
      --reviewed-sha256 <SHA256>

  -h, --help
          Print help
```

## tm context diff

```text
Show exact local differences for managed files

Usage: tm context diff [PATH]

Arguments:
  [PATH]

Options:
  -h, --help  Print help
```

## tm context edit

```text
Edit global settings in $VISUAL or $EDITOR

Usage: tm context edit

Options:
  -h, --help  Print help
```

## tm context explain

```text
Show an effective value and its source

Usage: tm context explain [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
      --cwd <PATH>  Repository path (default: cwd)
      --json
  -h, --help        Print help
```

## tm context get

```text
Read a value from the global settings file

Usage: tm context get [KEY]

Arguments:
  [KEY]

Options:
  -h, --help  Print help
```

## tm context history

```text
Show context Git history for a configuration file

Usage: tm context history <FILE>

Arguments:
  <FILE>

Options:
  -h, --help  Print help
```

## tm context hooks

```text
Inspect and test event hooks

Usage: tm context hooks <COMMAND>

Commands:
  list    List the global and project hooks in effect here
  log     Read hook receipts as JSON lines
  sample  Print an example event
  test    Run a hook for a saved event and print its result
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm context hooks list

```text
List the global and project hooks in effect here

Usage: tm context hooks list

Options:
  -h, --help  Print help
```

## tm context hooks log

```text
Read hook receipts as JSON lines

Usage: tm context hooks log [OPTIONS]

Options:
      --hook <HOOK>
  -h, --help         Print help
```

## tm context hooks sample

```text
Print an example event

Usage: tm context hooks sample <EVENT>

Arguments:
  <EVENT>

Options:
  -h, --help  Print help
```

## tm context hooks test

```text
Run a hook for a saved event and print its result

Usage: tm context hooks test --event <FILE> <ID>

Arguments:
  <ID>

Options:
      --event <FILE>
  -h, --help          Print help
```

## tm context import

```text
Merge a YAML or JSON preferences file into this machine's settings.json

Usage: tm context import <FILE>

Arguments:
  <FILE>

Options:
  -h, --help  Print help
```

## tm context pause

```text
Pause live context deploys and notices until resumed

Usage: tm context pause [REASON]

Arguments:
  [REASON]  Optional reason shown in context status

Options:
  -h, --help  Print help
```

## tm context plan

```text
Show the validated create, update, conflict, and removal plan

Usage: tm context plan [OPTIONS]

Options:
      --machine <MACHINE_ID>
      --all
      --json                  Emit the plan as JSON
      --sets <SETS>           Preview these comma-separated context sets on this machine
  -h, --help                  Print help
```

## tm context proposals

```text
List received peer proposals on the context writer

Usage: tm context proposals [OPTIONS]

Options:
      --json  Emit proposals as JSON
  -h, --help  Print help
```

## tm context propose

```text
Write a preserved peer edit proposal and deliver it to the writer

Usage: tm context propose [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
  -m, --message <NOTE>
  -h, --help            Print help
```

## tm context publish

```text
Validate, commit, and fast-forward-only publish the writer checkout

Usage: tm context publish [OPTIONS]

Options:
  -m, --message <SUMMARY>  Short summary of this context change for live agents (required when committing dirty changes)
  -h, --help               Print help
```

## tm context reject

```text
Reject and delete a proposed edit on the context writer

Usage: tm context reject <ID>

Arguments:
  <ID>

Options:
  -h, --help  Print help
```

## tm context restore

```text
Restore a managed file from applied or desired bytes

Usage: tm context restore --from <SOURCE> <PATH>

Arguments:
  <PATH>

Options:
      --from <SOURCE>  [possible values: applied, desired]
  -h, --help           Print help
```

## tm context resume

```text
Resume live context deploys and notices

Usage: tm context resume

Options:
  -h, --help  Print help
```

## tm context schema

```text
Print the configuration JSON Schema

Usage: tm context schema

Options:
  -h, --help  Print help
```

## tm context set

```text
Set a global setting from a YAML value

Usage: tm context set <KEY> <VALUE>

Arguments:
  <KEY>
  <VALUE>

Options:
  -h, --help  Print help
```

## tm context skill

```text
Stage project Agent Skills into the global context repository

Usage: tm context skill <COMMAND>

Commands:
  add   Stage project skills into the context repository (no names: restage everything already staged)
  list  List project skills and whether they are staged in the context repository
  help  Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm context skill add

```text
Stage project skills into the context repository (no names: restage everything already staged)

Usage: tm context skill add [OPTIONS] [NAME]...

Arguments:
  [NAME]...  Skill names to stage (default: restage every skill already staged)

Options:
      --cwd <PATH>         Project root (default: cwd)
      --yes                Apply without prompting
      --dry-run            Print the staging plan without writing files
      --overwrite-context  Restage over a staged copy that was edited in the context repository, discarding those edits
  -h, --help               Print help
```

## tm context skill list

```text
List project skills and whether they are staged in the context repository

Usage: tm context skill list [OPTIONS]

Options:
      --cwd <PATH>  Project root (default: cwd)
      --json        Emit as JSON
  -h, --help        Print help
```

## tm context status

```text
Report source, desired, applied, and managed-target state

Usage: tm context status [OPTIONS]

Options:
      --all   Include the machine id and selected sets in every row
      --json  Emit the status as JSON
  -h, --help  Print help
```

## tm context update

```text
Explicitly fast-forward a clean checkout to remote main

Usage: tm context update

Options:
  -h, --help  Print help
```

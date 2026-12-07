---
title: "tm show"
description: "Show a projection of one session, projection first: `tm show turns <session>` (record | context | turns | mail | changes | prompts | output)"
order: 18
---

```text
Show a projection of one session, projection first: `tm show turns <session>` (record | context | turns | mail | changes | prompts | output)

Usage: tm show [OPTIONS] [SESSION]
       tm show <COMMAND>

Commands:
  changes       Per-tool file mutations the session made (--diff for bodies)
  context       Condensed context: summary chunks + a denoised tail of the transcript [aliases: ctx]
  launch-token  Inspect a launch token in this machine's own records; emits JSON
  mail          Durable messages queued for a session but not yet delivered
  output        Literal final agent output without PTY or truncation
  prompts       Verbatim human turns (--feedback for mid-session send/command/answer control turns)
  record        Full machine record: state, pid, paths, exit code [aliases: status, stat]
  summary       Print the whole rolling summary for a session [aliases: sum]
  tail          Tail a session's PTY transcript (--full prints everything)
  turns         Structured turn-by-turn: tool calls, messages and questions
  help          Print this message or the help of the given subcommand(s)

Arguments:
  [SESSION]  Session id (or `latest`) to show the record for

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
  -h, --help                  Print help
```

## tm show changes

```text
Per-tool file mutations the session made (--diff for bodies)

Usage: tm show changes [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --json                  Emit the change list as JSON
      --diff                  Print each change's unified diff
  -h, --help                  Print help
```

## tm show context

```text
Condensed context: summary chunks + a denoised tail of the transcript

Usage: tm show context [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --tail-lines <N>        [default: 30]
      --since-seq <SEQ>
      --consumer <NAME>
      --advance               Store the returned cursor for this consumer
      --json                  Emit as JSON
  -h, --help                  Print help
```

## tm show launch-token

```text
Inspect a launch token in this machine's own records; emits JSON

Usage: tm show launch-token [OPTIONS] <TOKEN>

Arguments:
  <TOKEN>

Options:
      --repair  Reconcile orphaned pending or unproved failed receipts with session records and retain the outcome; a launch that may still be running stays unsettled
  -h, --help    Print help
```

## tm show mail

```text
Durable messages queued for a session but not yet delivered

Usage: tm show mail [OPTIONS] [SESSION]

Arguments:
  [SESSION]  Read one recipient's queue instead of summarizing every mailbox. Your own session, without --json or --history: also consumes what it prints, so it is not delivered again

Options:
      --all      Include recipients that are no longer live (their mail will never be delivered)
      --json
      --history  Single-recipient view only: include mail already delivered (kept as evidence)
  -h, --help     Print help
```

## tm show output

```text
Literal final agent output without PTY or truncation

Usage: tm show output [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --json                  Emit the output record as JSON
  -h, --help                  Print help
```

## tm show prompts

```text
Verbatim human turns (--feedback for mid-session send/command/answer control turns)

Usage: tm show prompts [OPTIONS] [SESSION]

Arguments:
  [SESSION]  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --feedback              Show verbatim mid-session control turns (send/command/answer) instead of user prompts
      --substantive           Keep only substantive entries
      --json                  Emit as JSON (complete)
      --all                   Print every turn in full instead of the newest few, shortened
  -h, --help                  Print help
```

## tm show record

```text
Full machine record: state, pid, paths, exit code

Usage: tm show record [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
  -h, --help                  Print help
```

## tm show summary

```text
Print the whole rolling summary for a session

Usage: tm show summary [OPTIONS] [SESSION]

Arguments:
  [SESSION]  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --all-machines          List latest summaries across the coordinator and every peer
  -n, --limit <LIMIT>         Maximum native Codex activity entries or --all-machines sessions shown [default: 50]
      --since <DURATION>      Only include summary chunks from the last duration (for example 2h, 45m, 3d)
      --since-seq <N>         Only include summary chunks after this raw event-log cursor
      --consumer <NAME>       Read the since cursor for this consumer from the scope cursor store
      --advance               Advance the named consumer cursor after reading
      --json                  Emit JSON
  -h, --help                  Print help
```

## tm show tail

```text
Tail a session's PTY transcript (--full prints everything)

Usage: tm show tail [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
  -n, --lines <LINES>         [default: 50]
      --bytes <BYTES>         Most bytes of the initial tail, newest kept (0 for no limit) [default: 16384]
  -f, --follow                Follow the transcript as it grows
      --no-ansi               Strip ANSI escapes from the output
      --full                  Print the entire transcript
  -h, --help                  Print help
```

## tm show turns

```text
Structured turn-by-turn: tool calls, messages and questions

Usage: tm show turns [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Session id (or `latest`)

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --json                  Emit the turn list as JSON
      --final                 Print only the literal final assistant output
      --last <N>              Only the newest N turns (default 10 in text output)
      --since <DURATION>      Only activity from the last duration (e.g. 5m, 2h)
      --all                   Print every turn and every activity row instead of the bounded summary
  -h, --help                  Print help
```

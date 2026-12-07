---
title: "tm list"
description: "Show live and recently closed Team Machine sessions (--latest prints just the id) [aliases: ls, ps]"
order: 9
---

```text
Show live and recently closed Team Machine sessions (--latest prints just the id)

Usage: tm list [OPTIONS]

Options:
      --scope <NAME>            Narrow to one stored scope instead of the current Git project (combines with --all for that scope on every machine)
      --all                     Include every scope on every federated machine (combines with --scope)
      --ended                   Include all ended sessions from the archive
      --ended-since <DURATION>  Include sessions that ended within this long ago (for example 24h), read through the age index instead of the whole archive
      --latest                  Print just the id of the most recent session
      --json                    Emit manager-friendly JSON
  -l, --wide                    Show diagnostic columns (id, slug, pid, protocol, build, and cwd)
      --internal                Show individual workflow workers and roster-hidden jobs (peer exec shells, canaries)
      --machine <MACHINE>       Only sessions on this federated machine (id, label, or hostname); includes every scope unless --scope narrows it
      --tag <TAG>               Only sessions whose summary is tagged with this topic (repeatable, any-match; synonyms fold, e.g. ios->mobile)
      --waiting-on <TARGET>     Only sessions waiting on user|ci|agent|external
      --history                 List recent sessions and external Codex logs for a scope, with timestamps, topics and native ids
      --model <MODEL>           With --history, keep sessions whose model name contains this value
      --since <DURATION>        With --history, only include sessions updated within e.g. 3d, 12h, 45m
  -n, --limit <LIMIT>           With --history, maximum sessions to show (default 20, 0 for unlimited)
      --children [<SESSION>]    Only the children of SESSION (default: this session) on every machine, with the tasks each holds
      --subtree                 With --children, include every descendant, indented under its parent
      --turns <N>               With --children, add each child's last N turns of output text, a running turn's so far included
      --tools                   With --turns, add a one-line count of the tools each turn called
  -h, --help                    Print help
```

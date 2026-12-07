---
title: "tm search"
description: "Full-text search sessions, summaries, and external Codex logs"
order: 13
---

```text
Full-text search sessions, summaries, and external Codex logs

Usage: tm search [OPTIONS] [QUERY]...

Arguments:
  [QUERY]...  Search literal terms, or prefix a regex with re:; omit with --human to list human turns

Options:
      --tracked-only          Search only Team Machine sessions, excluding native provider archives
      --scope <NAME>          Limit to a specific scope
      --all                   Search every scope instead of just the current repo scope
      --since <DURATION>      Only search recent activity, e.g. 3d, 12h, 45m
  -n, --limit <LIMIT>         [default: 50]
      --json                  Emit matches as JSON
      --kind <KINDS>          Keep only these event kinds, comma-separated (e.g. user_message,send,summary)
      --human                 Keep only directly-human turns: user prompts and human send/answer/command (relayed agent mail excluded) [aliases: --prompts]
      --self                  Include the calling session's own hits (excluded by default)
      --per-session <N>       Max hits surfaced per session so one chatty session can't evict others (0 = no cap) [default: 3]
      --machine <MACHINE_ID>  Execute search on one federated machine (id or label)
      --all-machines          Execute bounded search projections across every connected machine
      --local                 Search only this machine instead of the whole fleet
      --tag <TAG>             Scope the search to sessions tagged with this topic (repeatable, any-match; synonyms fold, e.g. ios->mobile)
      --waiting-on <TARGET>   Scope the search to sessions waiting on user|ci|agent|external
      --archive               Search the full compact agent history in the retention destination, older than the local index window
  -h, --help                  Print help
```

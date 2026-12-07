---
title: "tm stop"
description: "End one session, a scope, or all live agents, along with the sub-agents they spawned [aliases: kill]"
order: 19
---

```text
End one session, a scope, or all live agents, along with the sub-agents they spawned

Usage: tm stop [OPTIONS] [SESSION]

Arguments:
  [SESSION]  Session id or alias to stop, or a launch token (lt-...) to fence a launch that has not started

Options:
      --reason <REASON>        Record why this session is being stopped
      --machine <MACHINE_ID>   Require the session target to belong to this federated machine
      --scope <SCOPE>          Stop every live agent in a scope
      --all                    Stop every live agent on this machine
      --idle-headless          Only target idle headless agents; dry-run unless --yes is passed
      --older-than <DURATION>  Minimum idle age for --idle-headless cleanup, e.g. 2h or 45m
      --yes                    Actually stop --idle-headless cleanup matches
      --preserve-children      Stop this session; worker sub-agents keep running as roots
      --successor <SESSION>    Move the stopped session's open tasks and live children to this live session before stopping
      --orphan-ok              Stop even though the session owns open tasks or live children (orphans them)
  -h, --help                   Print help
```

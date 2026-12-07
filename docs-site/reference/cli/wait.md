---
title: "tm wait"
description: "Run something slow detached, then sleep instead of polling it"
order: 21
---

```text
Run something slow detached, then sleep instead of polling it

Usage: tm wait [OPTIONS] [JOB] [TARGET]

Arguments:
  [JOB]     Read a started job's state, or `cancel <job>` to stop one
  [TARGET]  Target job when the first argument is `cancel`

Options:
      --exec <COMMAND>           Shell command to run detached. When it finishes it wakes the session, unless it exits 80 (the waiter already has the result). A command that finishes while arming (within eight seconds, or five for an execution target) prints its result from this call instead. Refused if this session already has a live job on the same command. Commands starting with ssh are refused because the timeout cannot reach the remote side: use `tm run --wait --machine <machine> --wait-timeout <d> -- <cmd>`
      --rearm-on-reboot          Rearm this --exec watcher after a reboot with its original deadline. Reply, task, board and delayed-wake watchers always recover on their own; a local PID watch is recorded as exited
      --reply <SESSION>...       Wait for replies or handoffs from spawned agents. The first to reply, finish, ask, end or stall wakes you. --timeout counts time with no progress from any of them, so agents that are still working never trip it
      --task <TASK>              Wait for a task to be done or blocked, or for its unfinished claim to be released
      --board <LANE>             Wait for new blockers, a group of completed tasks, or a digest of unread changes on a lane task
      --done <DONE>              Wake when this many tasks are newly done
      --digest <DIGEST>          Interval for a digest of unread changes, such as 20m
      --pid <PID>                Wait once for this local process to exit. The wake shows it ended, not that it succeeded, so read the original command's receipt. For a command you have not started yet, use --exec
      --process-exit <PID>       Wait in the foreground for a local process to exit. Exits 0 when the process ends or is already gone, 1 on --timeout. Success is in the original receipt
      --timeout <DURATION>       Deadline for the command (default 30m, max 12h). A watcher that reports progress through $TM_WAIT_PROGRESS (watch-ci, reply watchers) restarts the clock, so the deadline then counts time with no progress, still capped at 12h. A monitor that reports healthy coverage through $TM_WAIT_OBSERVED never restarts it, but two healthy expiries may rearm
      --wall-timeout <DURATION>  Maximum wall time from the start, even when the watcher reports progress (max 12h)
      --label <TEXT>             What this wait is for
      --session <SESSION>        Session to wake when the command finishes (default: the calling session). From a session, the target must be on the same machine. Your credentials do not carry over to another session
      --local                    Run --exec or resolve --pid on this machine instead of the workspace's execution target
      --list                     List this session's wait jobs, or --session's. Outside a session, lists the running ones. For a session on another machine, lists its open waits on every machine
      --all                      With --list, every wait job on this machine
      --cancel <JOB>             Cancel a running wait job without waking the session
      --transfer <JOB>           Move a running wait job to a live --session successor without restarting its command. A job armed by a session needs a successor on the job's machine. Run this on the machine where the job started
      --open <SESSION>           Ask the fleet whether SESSION is waiting on a wait job or running a command it started (such as a provider background task). Exits 0 and lists each open job with its machine, 1 if none, 2 if the fleet did not answer. Check this before calling a session idle
      --full                     Print the masked command and whole log; with --list, print every job
      --json                     Emit the job record as JSON
  -h, --help                     Print help
```

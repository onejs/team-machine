---
title: Scale a project with leads, workers and slots
description: Run a lead and a pool of quiet workers on one project without duplicate work, status chatter or polling loops.
order: 12
---

Past two or three concurrent agents, manual orchestration gets in the way. Leads spend turns asking workers for status, and two workers pick up the same bug.

The setup here is one **lead** per project area, a task tree shaped into short dependent series, auto-filling **task slots**, and workers that record results on their tasks instead of sending status messages. A cross-project coordinator is optional. Most people talk straight to one lead per project.

## 1. Create a lane task

Give each project or product area one parent lane task.

```sh
tm task create "Mobile app polish" --priority high
```

The lead owns this lane, does the main-path work itself, and puts independent side work into tasks underneath it.

## 2. Shape work into dependent series

Break the lane into series of 3 to 10 related tasks, linked with `--blocked-by` where order matters. Write each task so a worker can run it without asking questions:

```sh
tm task create "Fix keyboard scroll inset" --parent <lane-id> --body "Goal, files, verification..."
tm task create "Verify scroll inset on iOS simulator" --parent <lane-id> --blocked-by <first-id>
```

Label a series that needs a specific model or hardware (`model:opus`, `effort:hard`, `compact:500000`, `needs-mac`).

## 3. Turn on auto-filling slots

Instead of spawning an agent per task by hand, set a slot limit on the lane:

```sh
tm task slots <lane-id> --limit 3 --group lg --effort standard
tm task slots <lane-id> --preview
```

- Team Machine claims ready tasks, launches workers up to the limit, and keeps each worker on its series until the series is empty.
- A stalled or replaced worker cannot overwrite status or release a claim that another session now holds.
- With the shipped `task-notice` schedule enabled, editing a task while a worker is mid-run sends that worker a one-line update on its next turn.

## 4. Keep work quiet and share directly

Give workers three instructions:

1. **Record progress on the task, not in mail.** Write short milestone notes on the task when a commit lands or a phase changes.
2. **Message only on blockers.** Send mail to the lead or another worker only when something directly delays the work. Skip thanks and status acknowledgments.
3. **Share results directly.** When a worker finishes screenshots, a video or an answer you asked for, it runs `tm share` itself instead of routing it through the lead.

Throttle the lead's inbound mail so routine completions arrive together. Your own messages arrive immediately:

```sh
tm session inbox throttle <lead> --interval 10m
```

Between bursts of work, arm a board wait and end the turn instead of polling:

```sh
tm wait --board <lane-id> --digest 1h
```

The lead sleeps until the digest fires, a blocker arrives, or you send a message.

## 5. Optional coordinator

If you run several lanes across repositories, a coordinator agent can route your requests to the right lead and watch for cross-project blockers. Leads, workers and slots work without one.

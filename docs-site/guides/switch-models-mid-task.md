---
title: Switch models and machines mid-task
description: Hand a running session to another model, provider or machine while keeping its slug, tasks and native thread history.
order: 11
---

You might start an architecture design on Claude Opus, hand a hot-path Rust fix to Codex, return to Claude for UI polish, or move a detached session from your laptop to a desktop builder before closing the lid. Switching models, providers or hosts mid-task keeps the session's identity, task claims and history.

## Hand off to another model or provider

Write a short handoff file (goal, current state, branch and files, exact next step), then respawn the session under a new model or size group:

```sh
tm session respawn <session> --who model:codex-high --handoff handoff.md
```

- The successor keeps the session's slug, parent, task claims and lineage. It is not a separate `-2` copy.
- `--who` takes an ordered fallback list (`--who model:claude-opus,group:lg`), so the switch still works if the first choice is unavailable.

## Switch back and keep your earlier provider thread

Every respawn carries forward a map of the session's native provider threads. Say a session starts on Claude, switches to Codex for two turns, then switches back to Claude:

```sh
tm session respawn <session> --who model:claude-opus --handoff handoff.md
```

Team Machine finds the earlier Claude thread in the session's succession chain, resumes it natively, and sends only the intervening Codex turns as a delta prompt.

## Move a live session to another machine

To move an idle, detached session to another paired machine:

```sh
tm session respawn <session> --resume --machine desk
tm session respawn <session> --resume --machine desk --tree   # move its child workers too
```

The session keeps its ID and parent. If the target machine has the same account and provider version, the next turn can reuse the provider's prompt cache.

## Keep the agent here, run shell commands elsewhere

To get faster compiles or Linux tooling without moving the session, give it a remote execution target instead:

```sh
tm run --group lg --execution-target linux-builder --prompt "Profile the sync writer"
tm session shell linux-builder    # switch an already-running session's shell target
```

The session's shell commands run on the remote builder while the chat stays where you launched it.

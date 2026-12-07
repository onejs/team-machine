---
title: "CLI reference"
description: "Every tm session command with its flags, generated from the binary."
order: 1
---

This reference is generated from `tm help`. Run `tm <command> --help` for the same text on your machine.

- [`tm account`](/reference/cli/account): Select and inspect provider accounts
- [`tm app`](/reference/cli/app): The phone and desktop apps: connect, relay, alert, secret, messenger, open
- [`tm attach`](/reference/cli/attach): Attach this terminal to a live session's raw PTY
- [`tm context`](/reference/cli/context): Manage synced context and local configuration
- [`tm daemon`](/reference/cli/daemon): Run or supervise the local daemon (serve|api|install|restart|status|logs|uninstall)
- [`tm finish`](/reference/cli/finish): Finish a session: record its result, notify its parent once, free its simulators and browsers
- [`tm git`](/reference/cli/git): Worktree, drift, recovery and why: Git work owned by sessions
- [`tm list`](/reference/cli/list): Show live and recently closed Team Machine sessions (--latest prints just the id) [aliases: ls, ps]
- [`tm machine`](/reference/cli/machine): Inspect or rename this machine's stable identity
- [`tm profile`](/reference/cli/profile): List, inspect, edit, and control profiles
- [`tm run`](/reference/cli/run): Launch an agent session or run a job [aliases: r]
- [`tm search`](/reference/cli/search): Full-text search sessions, summaries, and external Codex logs
- [`tm send`](/reference/cli/send): Send text into a live session (labelled as a send event) [aliases: msg]
- [`tm session`](/reference/cli/session): Manage a session (resume, respawn, pause, handoff, rename, inbox)
- [`tm setup`](/reference/cli/setup): Set up Team Machine on this computer
- [`tm share`](/reference/cli/share): Share a reply, text, a file, a folder, or a link
- [`tm show`](/reference/cli/show): Show a projection of one session, projection first: `tm show turns <session>` (record | context | turns | mail | changes | prompts | output)
- [`tm stop`](/reference/cli/stop): End one session, a scope, or all live agents, along with the sub-agents they spawned [aliases: kill]
- [`tm task`](/reference/cli/task): Create, list, update, and staff tasks
- [`tm wait`](/reference/cli/wait): Run something slow detached, then sleep instead of polling it
- [`tm workflow`](/reference/cli/workflow): List, validate, or run configured workflows

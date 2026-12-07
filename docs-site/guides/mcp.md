---
title: Connect an MCP client
description: Control Team Machine sessions, tasks, inbox questions and shares from Claude Desktop, Cursor or any MCP client.
order: 10
---

`tm daemon mcp` exposes your local Team Machine fleet as Model Context Protocol (MCP) tools. Claude Desktop, Cursor or any other MCP client can then list sessions, send messages, answer inbox questions, share links, work with tasks and wait on them. Run it on a machine with a running daemon (check with `tm daemon status`).

## Claude Desktop and Cursor (stdio)

With stdio, the MCP client launches `tm daemon mcp` itself. Find the absolute path with `command -v tm`.

In Claude Desktop, open **Settings > Developer > Edit Config**, add `team-machine` under `mcpServers` and restart:

```json
{
  "mcpServers": {
    "team-machine": {
      "command": "/absolute/path/to/tm",
      "args": ["daemon", "mcp"]
    }
  }
}
```

In Cursor, add the same entry to `~/.cursor/mcp.json` (or `.cursor/mcp.json` per project) with `"type": "stdio"`.

The MCP process uses the same local daemon connection and session authorization as the CLI. Launched from inside a wrapped session, it enforces that session's permission grants.

## Streamable HTTP

For clients that connect over HTTP, start the endpoint:

```sh
tm daemon mcp --http
```

It listens on `http://127.0.0.1:7788/mcp`. Pass a port after `--http` to change it. Every request needs the daemon bearer token in the `Authorization` header:

```json
{
  "mcpServers": {
    "team-machine": {
      "url": "http://127.0.0.1:7788/mcp",
      "headers": {
        "Authorization": "Bearer ${env:TM_DAEMON_TOKEN}"
      }
    }
  }
}
```

Requests without session actor headers run as the daemon's service principal. A client acting for a wrapped session can pass `x-team-machine-actor-id` and `x-team-machine-actor-token` so the daemon checks that session's grants. See [daemon credentials and grants](/guides/typescript-client#connect-and-list-sessions).

## Available tools

- **Sessions:** `sessions_list`, `sessions_show`, `sessions_send` (returns a delivery receipt saying whether the mail was delivered, queued or refused), `sessions_answer`.
- **Inbox and shares:** `inbox_list`, `inbox_answer`, `share_list`, `share_url`.
- **Tasks:** `tasks_list`, `tasks_show`, `tasks_create`, `tasks_update`. Pass the daemon-side project path as `cwd`.
- **Waiting:** `wait_task` returns when a task becomes `blocked`, `done` or `canceled`, or after 30 seconds at most. `wait_open` checks whether a session is waiting on a job.

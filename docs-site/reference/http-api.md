---
title: HTTP API
description: The daemon's four data lanes (live sync, WebSocket, REST and RPC) and its OpenAPI schema.
order: 2
---

The daemon listens on `127.0.0.1:7777` by default. It serves the CLI, the web, macOS and iOS apps, and paired peers. Change the bind address or port with `tm daemon install --bind <address> --port <port>`.

On first start the daemon writes a bearer token to `~/.team-machine/serve-token`. Send it in the `Authorization` header on every request:

```sh
TOKEN=$(cat ~/.team-machine/serve-token)
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7777/doc
```

`/doc` serves the live OpenAPI specification describes every HTTP route and payload type. The `@teammachine/client` TypeScript SDK is generated directly from `/doc` (see [TypeScript client guide](/guides/typescript-client)).

## Four data lanes

- **Live sync (`/zero`)** carries small reactive state: sessions, tasks, machines, accounts, inbox items, share metadata and workflows. The phone, Mac and web apps read it live and never poll REST.
- **WebSocket** carries PTY byte streams and assistant text while it is still streaming.
- **On-demand REST** serves large or targeted reads: full transcripts, working-tree diffs (`/api/sessions/{id}/diff`), commit attribution, share downloads and single-item lookups such as `GET /api/inbox/{id}`, which accepts question IDs and share IDs, including settled answers.
- **RPC and mutations** change state: `send`, `answer`, `spawn`, `respawn`, `stop`, `inbox/answer` and `share`. They return a receipt, and the new state arrives through live sync.

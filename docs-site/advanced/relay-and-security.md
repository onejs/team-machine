---
title: Relay and security
description: Encrypted off-network sync, device pairing, session permission sets and macOS computer-use grants.
order: 4
---

By default the daemon listens only on `127.0.0.1:7777`, transcripts stay on your disks, and nothing leaves your network until you turn on remote access or the encrypted relay.

## The encrypted relay

The relay keeps your phone and web app in sync away from home. A writer on one of your machines publishes an encrypted index of small structured state: sessions, tasks, machines, inbox items and share metadata. The index can be rebuilt at any time. Terminal streams, full transcripts and large diffs never go to the relay and load from your machines when you open them.

```sh
tm app relay status            # relay policy and writer health
tm app relay on                # enable across paired machines
tm app relay off               # disable and stop writers
tm app relay status --local
tm app relay spend inspect     # inspect current window and daily spend cap
```

A spend limit caps relay writes. Session logs stay on the machine that ran the session, and task state stays in your configured task store.

## Pairing phones and remote devices

On your home network or Tailscale, `tm app connect` pairs your phone directly with a generated bearer token, which the phone keeps in the iOS Keychain.

The daemon never accepts pairing over a public tunnel. Away from home, a new device's key needs your approval. `pair open` gives your designated phone a short window to pair without that second step. Any other device waits until you compare its fingerprint with the one on the phone and approve it:

```sh
tm app relay pair open
tm app relay device approve <request-id>
tm app relay device revoke <device-id>
```

## Daemon authentication and permission sets

Once the daemon listens beyond loopback (`tm daemon install --bind 0.0.0.0`), every request needs a bearer token. Each session also runs under a named permission set, a `permissions` entry in `fleet.ts` that lists what it may do: `fleet.observe`, task writes, spawns, sending messages. An agent picks the permission set for its sessions, and the daemon enforces it on CLI, HTTP API and MCP calls.

## macOS computer-use permissions (`cua-driver`)

Agents that inspect or drive macOS apps go through a signed helper, `cua-driver`, under one of two fixed identities: one for sessions allowed to drive the UI and one for sessions that are not. macOS ties Accessibility and Screen Recording grants to those identities, so upgrading `tm` does not make you approve them again. Check or request grants with `tm setup permissions`.

## Where data lives

| Path | Purpose |
| --- | --- |
| `~/.team-machine/` | Local daemon state, logs, mailboxes and machine identity |
| `~/.team-machine/config/` | [Your tree](/concepts/the-tree): `fleet.ts`, models, agents, rules, schedules, events and scripts |
| `~/.team-machine/context` | Git-backed synced fleet settings |
| `~/.team-machine/bin` | Shell wrappers placed first on `PATH` |
| `~/.team-machine/secrets/` | Local secret files (such as tunnel PINs) |
| `.team-machine/` in a repo | That repository's agents, scripts, events and tool-call guards |
| `refs/team-machine/tasks/` | Git-backed task records (when using `tasks.store: git`) |
| `~/.worktrees` | Managed worktrees, `.archive` and `.trash` |

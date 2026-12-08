---
title: Add a second machine
description: Pair another Mac or Linux box so agents, builds and remote shells spread across your hardware automatically.
order: 2
---

Pairing a second Mac or a Linux build server gives your agents more CPU and RAM than one laptop has. Both machines then share one session list, task board, share catalogue and phone app.

Install Team Machine on the second machine first and sign in to your providers there, or let synced encrypted accounts carry the credentials over.

## On your primary machine

Make the daemon accept connections from peers, then create a one-shot pairing invite:

```sh
tm daemon install --bind 0.0.0.0
tm machine network invite --label desk
```

A non-loopback bind generates an access token for you. `--label` names the new machine. The invite prints a join URL and a QR code.

## On the second machine

```sh
tm machine network join http://<host>:7777/pair/<token>
```

Check the fleet from either machine:

```sh
tm machine list
tm run machine-capacity explain=true
tm machine network peers
tm machine network status
```

Sessions from both hosts now appear together in `tm list`, the web app, the Mac app and your iPhone.

## Put the extra machine to work

```sh
tm run --group lg "fix the sync race"          # automatic placement
tm run claude --machine desk                   # pin a specific machine
tm run --machine desk --wait -- bun test       # run a one-off command and print its output
tm run --execution-target desk --prompt "..."  # agent runs here, shell commands run on desk
tm session shell desk                          # switch a live session's shell target
tm session respawn <session> --resume --machine desk
```

- Automatic placement sends new work to a machine with CPU, memory and disk to spare.
- `--execution-target` keeps the session's UI or Mac context local and runs its shell commands, such as compiles and test suites, on the other machine.
- `--resume --machine` moves an idle, detached session to another host, bringing its managed Git worktree, uncommitted edits, ID, parent and warm prompt cache along. Add `--tree` to move its child workers too.
- If a paired machine goes offline, events and mail for it queue and catch up when it reconnects.

## Update or remove a machine

Run these from the coordinator machine. Machine ids come from `tm machine list`.

```sh
tm machine network update <machine-id>  # push the current binary to the machine and restart its daemon
tm machine network update all
tm machine network kick <machine-id>    # revoke a peer
```

To leave the network, run `tm machine network leave` on the machine that is leaving. A kicked machine can only rejoin with `tm machine network join --new-key <url>`.

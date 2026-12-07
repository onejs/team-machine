# Zero in Team Machine

Authoring guide for the control-room app's reactive data layer. General limesync/data
rules for deterministic mutators, named queries, permissions, and generated
registries live upstream. Team Machine adds a daemon-owned embedded sync host.

The data-lane decision is governed by
[`docs/data-routing.md`](../../docs/data-routing.md). Read it before adding a
projected field or a new request.

## Topology

```text
GUI client ── HTTP pull/push ──▶ daemon /zero ──▶ embedded Rust engine + SQLite
                                      │
                                      └── mutation trigger ──▶ daemon handlers
```

The GUI uses `limesync/zero` for the synced client, `limesync/client` to configure
HTTP transport for daemon and cloud origins, and `limesync/data` (`LocalDataStore`
with `limesync/data/local-persistence`) for device-local tables (`ui_state`,
`composer_draft`, `library_draft`, `library_meta`, `recent_message`,
`session_view_cursor` in `features/tm/localSchema.ts`). Local tables stay in an
isolated SQLite database (`team-machine-local.db` on native via `one/database`,
`bun:sqlite` on Linux desktop) or isolated IndexedDB (`limesync-local-team-machine`
on web with built-in cross-tab locking and conflict rebasing), so sync cache
resets never wipe user drafts or preferences. The engine authenticates
`/zero/pull`, `/zero/push`, and `/zero/wake`; the outer daemon middleware does
not duplicate those checks.

One loads `limesync:app` from the data sources through its Bun plugin. The
cloud worker, daemon writer bundle, and standalone tools use the same
registries through TypeScript paths after `limesync prepare`. The writer bundle
(`gui/scripts/bundle-cloud-writer.ts`) prepares those modules before `bun build`
so every `limesync:app` import resolves in the staged deploy snapshot. For a
standalone script or editor, run `bun run generate` from `gui` to refresh that
cache.

The SQLite store contains a derived read model and pending account actions.
Daemon startup rebuilds projected rows from durable session records, event logs,
task refs, project configuration, and Git. Live reconcile ticks then use the
same `SyncWriter` instance and its cursor. Preserve the store across restarts so
accepted account actions are not lost.

The iOS client keeps its Replicache stores in the app's Documents/SQLite
directory. Its shared connections await transaction boundaries on One's
native SQLite worker, including WAL checkpoints. File removal waits for
active transactions and the connection to close. The JavaScript bundle
requires a native build with `Database.openAsync`.

Reads bind keys directly to prepared statements and process results in
chunks. Writes bind individual Replicache values in batches within one
transaction. SQLite checkpoints WAL on the worker. After commits free pages,
periodic maintenance reclaims them with incremental vacuum and truncates
the WAL. Existing stores switch to incremental vacuum once they accumulate
enough free space to justify a rebuild.

On open, the native store can rebuild a detached cache when both Replicache
heads point to missing chunks and the remaining values contain only server
snapshots and their B-tree data. Stores containing local mutation commits
or unfamiliar records are preserved. When a reset finds unacknowledged
mutations, it keeps the store so the next client can replay them with their
original mutation IDs.

## Mutations

The daemon owns session, task, and inbox state. The engine parses each mutation
by name (`src/sync/mutation.rs`) and journals it in the push transaction, so an
acknowledged mutation survives a restart. Handlers run from that journal after
the acknowledgement; their failures arrive as `mutation.failed` WebSocket frames.
After a restart, interrupted mutations that are safe to repeat
(`DaemonMutation::replay_safe`) run again and the rest are reported failed. An
acknowledgement does not establish that a handler completed.

`machine.setAccountStatus` also commits a pending action and receipt in the
same transaction as the mutation id. The daemon drains pending actions after
startup, retries unconfirmed peer results, and publishes an applied or failed
receipt. Account decisions carry timestamps so older retries cannot override
newer decisions. This durability applies to account status, not to other
daemon mutations or direct requests.

Unacknowledged client writes survive app upgrades and automatic cache recovery. A new
mutator set opens a new client group and a schema change opens a new store, so
Lime Sync restores Replicache's mutation recovery. The current client pushes each
older group's pending mutations under its own connection and confirms them by a
pull for that group, and the server's last mutation id makes a repeat a no-op.
`dropAllDatabases` and `zero.delete()` keep any store whose enabled client group
still holds unacknowledged writes and report it in `kept`, so automatic recovery
preserves them. The explicit iOS cache reset removes all local Zero files before
the new runtime opens SQLite, including any writes the server has yet to receive.
A group the server reported missing is disabled and unrecoverable, as upstream.
Recovery stays within one storage key (one daemon machine or cloud network).
The daemon authorizes each recovered mutation against the current connection.

Mutators whose result must show at once write their row on both sides: the
client mutator through `ctx.tx`, and `sync::mutation::seed_rows` inside the push
transaction so the write survives the rebase. The daemon then settles it.

- `message.send` writes the outgoing `message` row (`status = sending`) so the
  feed renders the bubble from its ordinary `messagesBySession` query. The
  injection row replaces it at delivery, a held or rejected `send_outcome` folds
  onto it as `queued`/`failed`, and a handler failure marks it `failed`. Resend
  is the same mutation with the same id; `message.discard` deletes a row that is
  still `failed`. The encrypted cloud edge has no daemon replica to seed, so that
  carrier alone still draws a local row.
- `session.stop` writes `state = stopping`. Boards leave `stopping` rows out,
  projection ticks cannot repaint them, the daemon deletes the row when the stop
  lands and restores it when the stop fails.

`session.summarize`, `session.answer`, `session.command`, the inbox mutators and
the task mutators write nothing on the client; their result arrives through the
daemon's projected rows. The GUI keeps no hide list or watermark beside any of
them.

Most product callers issue mutations without awaiting a server return value.
Account changes await their receipt. Operations that require other returned
values, such as spawning a session, remain ordinary daemon requests.

## Reads

Structured rows are read from named Zero queries close to the feature that
renders them. Query helpers live in `data/<namespace>/queries.ts`. Do not add a
bridge that reacts to Zero by reloading the same data through REST.

The daemon projects rows through `src/sync/writer.rs`. Explicit shares carry
metadata only; file and folder bodies remain on-demand. Terminal text, large
diff bodies, and other high-volume streams keep their existing narrow lanes.
Task assignment labels use `task_assignment`, projected with the same authority,
upsert and prune as `task`. It contains identity, title, status and assignment
ranking fields, without the task document. Full task lists and selected task
details read `task`; opening a chat's task sheet point-reads its task bodies.
Finished chat rows and bounded activity groups are projected as `message` rows.
Turn views, prompt extraction, changes, and checkpoints fold the durable event
log directly; sync ticks do not build or write the legacy `turn` table.

## Schema

`features/tm/zeroSchema.ts` is the source of truth.
`scripts/generate-team-machine-zero-schema.ts` writes the ordered schema and client
fingerprint to `src/sync/zero-schema.json`. The Rust engine installs tables from
that document and `/api/zero/health` reads the live engine before returning the
same fingerprint.

After schema edits, run:

```sh
cd gui
bun scripts/generate-team-machine-zero-schema.ts
bun run typecheck
```

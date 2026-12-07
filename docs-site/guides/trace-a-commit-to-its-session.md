---
title: Trace a commit to its session
description: Trace any commit or line of code back to the agent session, model, prompt and task that wrote it.
order: 6
---

When ten agents commit in parallel, `git blame` only shows your own author name. Team Machine links each agent commit to the session, model, prompt and task that produced it, so you can find out weeks later why a line exists.

## Enable automatic commit tracing

Run this once in each repository you want traced:

```sh
tm setup git
```

`tm setup git` installs Git hooks and configures notes sync. After that, every commit made inside a wrapped Team Machine session gets:

- `Team-Machine-Session:` and `Team-Machine-Model:` trailers in the commit message.
- A Git note under `refs/notes/team-machine`, which travels with a normal `git push` and `git fetch`.

Use `tm setup git --dry-run` to preview the changes and `tm setup git --uninstall` to remove the hooks.

## Ask why a commit or line exists

```sh
tm git why commit <sha>          # session, model, task and prompt behind a commit
tm git why line src/auth.ts:42   # trace a single line of code through git blame
tm git why commits <session>     # list every commit produced by a session
tm git why session <session>     # read what a session was asked to do
```

With the session ID from the result, read what the session did:

```sh
tm show summary <session>
tm show turns <session>
tm show changes <session> --diff
```

## Freeze attribution

To keep a durable record for a release or security review, freeze a commit's attribution into a checkpoint:

```sh
tm git why checkpoint create <sha>
tm git why checkpoint list
tm git why checkpoint inspect <checkpoint-id>
```

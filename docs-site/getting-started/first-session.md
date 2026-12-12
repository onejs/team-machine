---
title: First session
description: Start your first chat in the Mac or web app, review its diff and commit. The same session works from the CLI.
order: 2
---

Start once [Team Machine is installed](/getting-started/install) and `tm setup check` shows your provider signed in. If it shows signed out, run the sign-in command it prints (for Claude Code, `claude auth login`).

## 1. Open the app and start a chat

Open **Team Machine** on your Mac ([download DMG](/downloads/TeamMachine.dmg)) or run `tm app open` to launch the built-in web app.

1. Click **New Chat** (**Cmd+N** on the Mac, **Cmd+Shift+O** in a browser), pick a project folder and choose a provider such as Claude Code or Codex.
2. Type a prompt and send. The reply streams in with tool calls and edits grouped inline.
3. Press **Cmd+\\** for **Split View**, which puts a second chat or the live **Diff** pane beside this one. **Cmd+J** docks a Ghostty terminal below.
4. In the **Diff** pane, switch between uncommitted changes, the whole branch or a single turn. Click a hunk to ask the agent about it, or use **Commit**, **Push** and **Open PR**.

When the Mac app is connected to its local daemon, choose **Project → Add a Folder…** in **New Chat**. Pick an existing folder or click **New Folder** to create one, then click **Use Folder**.

Each chat runs the provider's real CLI under Team Machine, so you can switch to its raw terminal or attach to it from any shell.

## 2. Or start from the terminal

`cd` into a project folder and run:

```sh
tm run claude
```

That opens Claude Code's own terminal, supervised by Team Machine. Use `codex`, `opencode`, `pi` or another provider name if that is the one you signed in to.

Press **F12** to detach. The agent keeps running:

```sh
tm list                        # sessions for this project
tm attach latest               # take the terminal back
tm stop latest                 # end the session
```

`tm list --all` shows every project. Rename a session with `tm session rename latest fix-login`, or reopen a closed one with `tm session resume`.

## 3. Try worktrees, tracing and model switching

Each of these works on its own once a session is running.

**Work in a worktree.** Start a background task in its own Git worktree so your main checkout stays clean:

```sh
tm run claude --slug fix-login --worktree fix-login --prompt "Find why the login test is flaky and fix it."
```

In a local Git repository, the worktree starts from your current commit. With `origin`, a worktree launched from `main` starts from `origin/main` or the project's configured base branch. See [worktrees and landing](/advanced/worktrees-and-landing).

**Inspect changes and search transcripts.**

```sh
tm show turns latest              # messages, tool calls and questions
tm show changes latest --diff     # files it changed
tm search "login test" --since 3d # search every session's transcript
```

**Trace any line back to its session.** After `tm setup git` in a repository, commits record the session, model and prompt that made them:

```sh
tm git why commit HEAD
tm git why line src/auth.ts:42
```

**Wait without polling.** Inside an agent session, sleep until a command exits or a worker finishes:

```sh
tm wait --exec 'bun test'     # wake when the command exits
tm wait --reply fix-login     # wake when that session replies or finishes
```

**Switch models or move machines mid-task.** Hand a session from Claude to Codex with a short note, or move an idle session (along with its worktree and uncommitted edits) to another machine:

```sh
tm session respawn fix-login --who model:codex --handoff handoff.md
tm session respawn fix-login --resume --machine desk
```

See [switching models and machines mid-task](/guides/switch-models-mid-task).

Next: [connect your phone and set up remote access](/getting-started/phone-and-web).

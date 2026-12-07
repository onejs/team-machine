---
title: Install
description: Install Team Machine on macOS or Linux in two minutes and verify your setup.
order: 1
---

Team Machine runs the coding agents you already use, so install one first, such as Claude Code or Codex. Setup reuses its sign-in or opens its login.

Nothing leaves your machine by default. The daemon listens only on `127.0.0.1:7777`, and transcripts stay on your disks.

## Fastest path: let your current agent set it up

If you already have Claude Code, Codex, OpenCode or Pi open, paste it this prompt. The **Agent setup** button on the homepage copies the same text.

```text
Set up Team Machine on this machine.

1. Install it if missing:
   curl -fsSL https://teammachine.sh/install.sh | sh
2. Run setup in a terminal so I can answer its questions.
   ~/.local/bin/tm setup
   Let me complete the provider's own sign-in if setup asks. Leave optional choices at their defaults and verify readiness with ~/.local/bin/tm setup check.
3. Ask me to choose a folder, then show me how to open the app (~/.local/bin/tm app open) or start a chat there with ~/.local/bin/tm run claude or the provider I use.
```

## Manual install (macOS Apple silicon and Linux)

```sh
curl -fsSL https://teammachine.sh/install.sh | sh && ~/.local/bin/tm setup
~/.local/bin/tm setup check
```

The installer checks the release checksum and links `~/.local/bin/tm`. To type plain `tm`, add `export PATH="$HOME/.local/bin:$PATH"` to your shell's startup file.

Setup asks questions, so run it in a terminal. In a script, use `tm setup --yes`.

### What `tm setup` does (and how to undo it)

1. **Checks Bun and your coding agents.** If you need Bun, setup prints the install command. If no installed agent is signed in, setup offers to run its native login and checks it again afterward.
2. **Offers to start a local daemon.** Setup uses `launchd` on macOS and user `systemd` on Linux. Undo a background service install with `tm daemon uninstall`.
3. **Prints your first chat command** once a provider is ready, usually `tm run claude`. Run it from your project folder.
4. **Offers shell wrappers, Git hooks and phone pairing.** Each defaults to No. Phone pairing can let the daemon accept network connections with a private token. Remove Git hooks with `tm setup git --uninstall` or bypass a wrapper for one command with `TM_NO_WRAP=1 claude`.

`tm setup --yes` takes every default without asking. It uses a daemon that is already running or installs the background service. Finish any provider login it asks for, then run `tm setup check`.

Next: [your first session](/getting-started/first-session).

### What you get by default

Team Machine ships a default [tree](/concepts/the-tree) of model choices and tool-call guards. You can ignore it to start. To change a default, add a file at the same path under `~/.team-machine/config/`.

## Verify your installation

`tm setup check` lists provider sign-in and daemon status first, then config, tool versions and optional features. Every problem row includes the command that fixes it. A daemon running in the foreground is fine for local chats.

## Desktop, web, iOS, Cloudflare and Docker

- **macOS app:** Download [TeamMachine.dmg](/downloads/TeamMachine.dmg) (Apple silicon, macOS 27 or later). After `tm setup` it connects to your local daemon on its own.
- **Web app:** Built into `tm`. Run `tm app open` to open it already signed in.
- **iOS app:** Install from the [App Store](https://apps.apple.com/app/team-machine/id6778793243) (iOS 17+), then run `tm app connect --setup` on your Mac or Linux host and scan the QR code.
- **Self-hosted remote access on Cloudflare:** Set up a named Cloudflare tunnel on your own domain (`tm daemon tunnel setup cloudflare --cf-type named --domain example.com`) or deploy the end-to-end encrypted Cloudflare Workers sync relay. See [Reach your phone away from home](/guides/reach-your-phone-away-from-home).
- **Linux native app:** See [Desktop, web and phone](/getting-started/phone-and-web) for workspace shortcuts and native app details.
- **Docker (Linux servers and CI):** See [Run with Docker](/getting-started/docker).

## Running individual setup steps

Every step in `tm setup` works on its own:

- **`tm daemon install`** installs the current `tm` binary as your background service and links `~/.local/bin/tm`. A source build replaces the running daemon only after you run it.
- **`tm setup shell --wrap claude,codex,opencode,pi,agy`** configures which provider CLIs are wrapped, adds a Git safety shim that blocks destructive resets in shared checkouts, and puts `tm` on `PATH` for non-interactive SSH shells.
- **`tm setup git`** enables commit tracing in the current repository (run once per repo).

## Building from source

To build `tm` from a repository checkout, install the Rust toolchain pinned in `rust-toolchain.toml` (native terminal libraries download as prebuilt archives during the build):

```sh
cargo build --locked --release --bin tm
./build/release/tm setup
```

To embed the web app inside your source-built binary, install Bun and build the client bundle first:

```sh
(cd gui && bun install --frozen-lockfile && bun run build:release)
TM_WEB_ASSETS="$PWD/gui/dist/assets" cargo build --locked --release --bin tm
```

---
title: Desktop, web and phone
description: Use the macOS, Linux, iOS and web apps on your local network, or away from home through your own Cloudflare account.
order: 3
---

The macOS, Linux, iOS and web apps share one interface and update live. Each connects to your local daemon, or away from home to your own Cloudflare tunnel or encrypted sync relay, and shows the same sessions, diffs, terminals, tasks and inbox as the CLI.

## Desktop workspace (macOS, Linux and desktop web)

The desktop apps and the web app use the same multi-pane workspace. Shortcuts use Cmd on a Mac and Ctrl elsewhere.

- **Split View (Cmd+\\):** opens a second pane beside the chat. It can hold another live **Chat** with its own composer, a **Terminal** (Ghostty on macOS, VTE on Linux), the **Diff** pane (uncommitted, branch or per-turn, with Commit, Push and Open PR), or a **Custom** pane. **Cmd+Shift+\\** closes it.
- **Bottom terminal (Cmd+J):** a resizable terminal under the active chat.
- **Command Palette (Cmd+K):** searches sessions, actions, tabs and themes. **Option+Enter** (**Alt+Enter** on Linux and Windows), or **Split** on a session result, opens that session beside the current chat.
- **Themes:** eight built in (Neutral, Warm Paper, Slate, Nord, Rosé Pine, Tokyo Night, Gruvbox and Everforest). You can also paste a VS Code color theme JSON under **Settings -> Appearance**.
- **Custom panes:** save a Markdown doc or a local dev server URL as a pane, so a spec or a running app stays next to your agents.
- **macOS:** AppKit with Liquid Glass, built-in Ghostty terminals, and screen sharing for remote Macs.
- **Linux:** GTK4 on Wayland, VTE terminals, and the system keyring for credentials.

## What every app can do

- **Read a clean chat.** Tool calls and file edits are grouped inline. Tap one to open its diff.
- **Switch to the raw terminal.** The terminal button in the composer flips between the chat view and the live PTY on iPhone, Mac, Linux and web.
- **Dictate and keep drafts.** Dictation audio goes to your daemon for transcription and is deleted afterward. The composer's `+` menu keeps reusable drafts and your recently sent or cleared messages.
- **Answer shares and approvals.** Screenshots, videos, proxied localhost dev servers and Markdown approval cards arrive in your inbox. Answering a card unblocks the waiting agent on whatever machine it runs on.
- **Approve secrets with Face ID.** When a script or agent runs `tm app secret <name>`, your phone asks for Face ID and seals the value to that one command.
- **Start and steer sessions on any machine.** Launch on any online machine, switch models or accounts, or send a priority message that skips an agent's mail throttle.

## Web app

Run `tm app open` on any machine running the daemon. A release build opens the built-in web app and signs your browser in. In a repo checkout with `gui/` dependencies installed, it starts the local dev server instead.

A narrow browser window gets the mobile layout and a wide one gets the desktop workspace.

## iOS app

Requires iOS 17 or later. Native UIKit with optional skins (Hardware, Retro Timeline and Y2K) that work with any colour theme.

**Stay in your chat while checking the rest of the fleet.** On iPhone, another session's update or live terminal pops up in a floating PiP card over the chat you are in, and the docked bottom sheet stays right beneath the composer. Pull up the sheet to check recent chats, machine load, or account headroom, reply to a second session or approval card, and drop back into the first chat in a few taps without losing your place.

1. Install it from the [App Store](https://apps.apple.com/app/team-machine/id6778793243).
2. On your Mac or Linux host, run:

```sh
tm app connect --setup
```

`--setup` makes the daemon reachable from your phone, creates an access token, and prints a QR code and pairing link. Scan the code in the iOS app and it saves the URL and token in the iOS Keychain.

To print a new QR code later:

```sh
tm app connect --lan           # local network address only
tm app connect --tailnet       # Tailscale address only
tm app connect --url <URL>     # custom URL or tunnel endpoint
tm app connect --no-qr         # pairing link only
```

## Remote access on your own Cloudflare account

At home, the apps reach your machines over the local network or Tailscale. Away from home you have two options, both on your own Cloudflare account:

- **A named tunnel:** create a tunnel with `cloudflared tunnel create` and point `tm daemon tunnel setup cloudflare --tunnel-id <uuid> --hostname tm.example.com` at it for a persistent address on your domain. New devices pair by approving a fingerprint.
- **The encrypted sync relay:** deploy the Orez sync Worker and Durable Objects (`gui/server/wrangler.cloud.toml`). Session history, project names, tasks and commands are encrypted on your machines before upload, so Cloudflare can relay them without reading or changing them.

Setup steps are in [Reach your phone away from home](/guides/reach-your-phone-away-from-home) and [Relay and security](/advanced/relay-and-security). If a phone cannot connect, its logs are on the host in `~/.team-machine/logs/device-logs/<device>.jsonl`.

## Native desktop apps

The macOS app needs Apple silicon and macOS 27 or later. Run `tm setup`, then download and open [TeamMachine.dmg](/downloads/TeamMachine.dmg).

The Linux app (GTK4 on Wayland, VTE terminals) builds from source in `gui/linux`, including as a Flatpak. On any platform, `tm app open` serves the web app.

## Send PIN

To require a PIN before remote sends or sensitive commands reach your agents:

```sh
tm setup pin set
tm setup pin status
```

The phone app and the CLI check the same PIN.

# Team Machine

Team Machine wraps the coding agents you already use, such as Claude Code and Codex, so you can see every session, attach to it from any terminal, and answer its questions from your phone. It runs a small daemon on your Mac or Linux machine. The terminal, a web app, a native Mac/Linux app and an iOS app all connect to that daemon.

[Website](https://teammachine.sh) · [Docs](https://teammachine.sh/overview) · [Mac app](https://teammachine.sh/downloads/TeamMachine.dmg) · [iOS app](https://apps.apple.com/app/team-machine/id6778793243)

With one machine and one signed-in provider you get a list of every session with a rolling summary, search across everything your agents did, an inbox that carries agent questions to your phone, and `tm git why commit <sha>` to find the session behind any commit. Add more accounts and machines later and it becomes a fleet, with load-aware placement, shared settings and automatic worktrees.

It is rough around the edges and still changing quickly.

## Install

```sh
curl -fsSL https://teammachine.sh | sh && ~/.local/bin/tm setup
```

See [Install](docs-site/getting-started/install.md) for setup options, Docker, and building from source.

Run `tm app open` to open the web app, `tm setup shell` to wrap your provider commands, and `tm setup git` in each repository where you want commit attribution.

## First session

Open a new shell, go to a repository and run:

```sh
tm run claude
```

Press F12 to detach. Then:

```sh
tm list              # your sessions
tm attach latest     # take the terminal back
tm show summary latest    # what it has been doing
tm search "auth bug" --since 3d
```

More in [First session](docs-site/getting-started/first-session.md).

## Phone app

The iOS app needs iOS 17 or later. Install it from the [App Store](https://apps.apple.com/app/team-machine/id6778793243), then run `tm app connect --setup` on your Mac or Linux host and scan the QR code. Run `tm app open` to open the web app. See [Desktop, web and phone](docs-site/getting-started/phone-and-web.md).

## Documentation

The user documentation is in [docs-site/](docs-site/index.md):

- [Getting started](docs-site/getting-started/install.md): install, first session, phone and web.
- [Your tree](docs-site/concepts/the-tree.md): the one folder of `define*` files that configures everything.
- [Concepts](docs-site/concepts/sessions.md): sessions, providers, accounts, machines, agents and skills, tasks, inbox, and the [glossary](docs-site/concepts/glossary.md).
- [Guides](docs-site/guides/two-subscriptions-at-once.md): two subscriptions at once, a second machine, phone access away from home, blocking commands, tracing commits.
- [CLI reference](docs-site/reference/cli/index.md), generated from `tm help` with `bun scripts/docs/gen-cli-reference.ts`.
- [Advanced](docs-site/advanced/load-and-placement.md): load and placement, worktrees and landing, synced settings, relay and security.
- [Configuration reference](docs-site/reference/config.md), generated from `config/config.schema.json` with `bun scripts/docs/gen-config-reference.ts`.
- [Troubleshooting](docs-site/troubleshooting.md) and [Privacy](PRIVACY.md).

## Contributing

See [Contributing](CONTRIBUTING.md) for the source build and
[Security](SECURITY.md) for private vulnerability reporting.

## Support

Team Machine is free and open source. If it earns a place in your day, [support my work on GitHub](https://github.com/sponsors/natew).

## License

[MIT](LICENSE). See [Third-party notices](THIRD_PARTY_NOTICES.md) for vendored code.

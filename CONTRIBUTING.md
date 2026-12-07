# Contributing

## Build on macOS

Run these commands in a terminal. Wait for the Command Line Tools installation
in the first step to complete before continuing.

```sh
xcode-select --install
curl -fsSL https://mise.run | sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
git clone https://github.com/onejs/team-machine.git
~/.local/bin/mise -C team-machine exec -- ~/.cargo/bin/cargo build --locked --bin tm
```

The executable is at `team-machine/build/debug/tm`. The repository pins the
Rust toolchain (native terminal libraries are fetched as prebuilt archives). See [First session](docs-site/getting-started/first-session.md)
to try the CLI with a provider you already use.

## Run the app demo

Open the web app with `?demo=1` or set `ONE_PUBLIC_TM_DEMO=1` when serving
or building the app on any platform. The demo uses 200 generated sessions and
streams several chats without a daemon. In the session list, open
`fleet-timeline-steady-state-profile` in the `team-machine` workspace to try
the 2,000-entry history and its attachments.

## Submit a change

Open a pull request with the behavior you changed and how you verified it.
For a bug fix, include the steps that reproduce the issue. Link related issues
and update the documentation when the change affects how people use the tool.

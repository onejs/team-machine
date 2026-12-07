---
title: "tm app"
description: "The phone and desktop apps: connect, relay, alert, secret, messenger, open"
order: 3
---

```text
The phone and desktop apps: connect, relay, alert, secret, messenger, open

Usage: tm app <COMMAND>

Commands:
  alert      Alert the user in connected apps; --strong also uses system notifications
  connect    Pair the Team Machine phone app to this machine and print a QR and link
  messenger  Manage connected Slack and Telegram bots
  open       Open the web app, or start its dev server from a source build
  relay      Manage relay access and phone pairing
  secret     Print a password saved on the owner's phone once they approve it with Face ID
  help       Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm app alert

```text
Alert the user in connected apps; --strong also uses system notifications

Usage: tm app alert [OPTIONS] [MESSAGE]

Arguments:
  [MESSAGE]  [default: "Agent needs your attention"]

Options:
      --title <TITLE>     Notification title [default: "Team Machine"]
      --severity <LEVEL>  How much response this needs. warn and critical forward to the coordinator and are what triage reads; inbox rules match on it [possible values: info, warn, critical]
      --strong            Use a system notification in addition to the in-app alert
      --subtle            Sound only, no system notification, whatever the severity implies
      --ref <URL>         A run, issue, or dashboard URL, handed to whoever triages this
      --require <WHAT>    Require scheduled handling, or accepted for durable coordinator receipt [possible values: handled, accepted]
      --no-local          Only broadcast to connected Team Machine apps
      --agents            Machine housekeeping for agents: mail the configured machine owner instead of the user's inbox and phone
      --json              Emit the delivery result as JSON
  -h, --help              Print help
```

## tm app connect

```text
Pair the Team Machine phone app to this machine and print a QR and link

Usage: tm app connect [OPTIONS]

Options:
      --simulator <UDID>  Pair the Dev (or else Release) app on an explicit booted simulator without printing credentials
      --setup             First make the daemon phone-reachable (rebind + token) via `daemon install`
      --bind <BIND>       Bind address to use with --setup (default 0.0.0.0 = LAN + tailnet) [default: 0.0.0.0]
      --token <HEX>       Token to use with --setup (auto-generated if omitted)
      --url <URL>         Override the embedded daemon URL (skip interface auto-detect)
      --tailnet           Only advertise the tailnet (Tailscale) address
      --lan               Only advertise the LAN address
      --no-qr             Suppress the terminal QR render
  -h, --help              Print help
```

## tm app messenger

```text
Manage connected Slack and Telegram bots

Usage: tm app messenger <COMMAND>

Commands:
  bind    Change the Team Machine target for a configured bot
  list    List configured messenger identities without secrets
  post    Post a message through a configured messenger account
  remove  Remove a configured messenger identity
  status  Show bridge and account connection state
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm app messenger bind

```text
Change the Team Machine target for a configured bot

Usage: tm app messenger bind [OPTIONS] <ID> <SESSION>

Arguments:
  <ID>
  <SESSION>

Options:
      --channel <CHANNEL>  Bind only this Slack channel to SESSION; other channels keep the account's binding
  -h, --help               Print help
```

## tm app messenger list

```text
List configured messenger identities without secrets

Usage: tm app messenger list [OPTIONS]

Options:
      --json  Emit JSON
  -h, --help  Print help
```

## tm app messenger post

```text
Post a message through a configured messenger account

Usage: tm app messenger post [OPTIONS] <ID> [TEXT]...

Arguments:
  <ID>
  [TEXT]...  Message text to post

Options:
      --route <MESSAGE_ID>    Accepted inbound route to reply to in its own channel thread
      --channel <CHANNEL_ID>  Channel for a top-level post (needs allowChannelPosts)
      --text-stdin            Read post text from stdin
  -h, --help                  Print help
```

## tm app messenger remove

```text
Remove a configured messenger identity

Usage: tm app messenger remove <ID>

Arguments:
  <ID>

Options:
  -h, --help  Print help
```

## tm app messenger status

```text
Show bridge and account connection state

Usage: tm app messenger status [OPTIONS]

Options:
      --json  Emit JSON
  -h, --help  Print help
```

## tm app open

```text
Open the web app, or start its dev server from a source build

Usage: tm app open [-- <ARGS>...]

Arguments:
  [ARGS]...  Extra arguments forwarded to `bun run dev`

Options:
  -h, --help  Print help
```

## tm app relay

```text
Manage relay access and phone pairing

Usage: tm app relay <COMMAND>

Commands:
  command  Read an existing command receipt on its requesting machine without replaying it
  device   Approve or deny a phone's pending device pairing
  off      Turn off the relay across all machines
  on       Turn on the relay across all machines
  pair     Arm a short window so the designated phone can finish pairing remotely
  spend    Inspect or change relay write limits
  status   Show relay status for this machine and the fleet
  writer   Start, stop, or repair the local relay writer
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm app relay command

```text
Read an existing command receipt on its requesting machine without replaying it

Usage: tm app relay command [OPTIONS] <COMMAND_ID>

Arguments:
  <COMMAND_ID>

Options:
      --json
  -h, --help  Print help
```

## tm app relay device

```text
Approve or deny a phone's pending device pairing

Usage: tm app relay device <COMMAND>

Commands:
  approve  Trust a pending device key after comparing its fingerprint with the phone
  deny     Reject a pending device key and clear the request
  revoke   Untrust an approved device so it can no longer read fleet data or refresh credentials
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm app relay device approve

```text
Trust a pending device key after comparing its fingerprint with the phone

Usage: tm app relay device approve <REQUEST-ID>

Arguments:
  <REQUEST-ID>

Options:
  -h, --help  Print help
```

## tm app relay device deny

```text
Reject a pending device key and clear the request

Usage: tm app relay device deny <REQUEST-ID>

Arguments:
  <REQUEST-ID>

Options:
  -h, --help  Print help
```

## tm app relay device revoke

```text
Untrust an approved device so it can no longer read fleet data or refresh credentials

Usage: tm app relay device revoke [OPTIONS] <DEVICE-ID>

Arguments:
  <DEVICE-ID>

Options:
      --yes   Skip the confirmation prompt
  -h, --help  Print help
```

## tm app relay off

```text
Turn off the relay across all machines

Usage: tm app relay off

Options:
  -h, --help  Print help
```

## tm app relay on

```text
Turn on the relay across all machines

Usage: tm app relay on

Options:
  -h, --help  Print help
```

## tm app relay pair

```text
Arm a short window so the designated phone can finish pairing remotely

Usage: tm app relay pair <COMMAND>

Commands:
  close  Close the pairing window immediately
  open   Let the designated phone pair over the tunnel, without a second approval
  help   Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm app relay pair close

```text
Close the pairing window immediately

Usage: tm app relay pair close

Options:
  -h, --help  Print help
```

## tm app relay pair open

```text
Let the designated phone pair over the tunnel, without a second approval

Usage: tm app relay pair open

Options:
  -h, --help  Print help
```

## tm app relay spend

```text
Inspect or change relay write limits

Usage: tm app relay spend <COMMAND>

Commands:
  inspect  Show effective limits, current usage, and retry times
  reset    Remove the override and return to compiled defaults without clearing usage
  set      Set a durable network override without clearing current usage
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm app relay spend inspect

```text
Show effective limits, current usage, and retry times

Usage: tm app relay spend inspect [OPTIONS]

Options:
      --json
  -h, --help  Print help
```

## tm app relay spend reset

```text
Remove the override and return to compiled defaults without clearing usage

Usage: tm app relay spend reset [OPTIONS] --confirm <NETWORK-ID>

Options:
      --confirm <NETWORK-ID>
      --json
  -h, --help                  Print help
```

## tm app relay spend set

```text
Set a durable network override without clearing current usage

Usage: tm app relay spend set [OPTIONS] --window-units <WINDOW_UNITS> --day-units <DAY_UNITS> --confirm <NETWORK-ID>

Options:
      --window-units <WINDOW_UNITS>
      --day-units <DAY_UNITS>
      --confirm <NETWORK-ID>
      --json
  -h, --help                         Print help
```

## tm app relay status

```text
Show relay status for this machine and the fleet

Usage: tm app relay status [OPTIONS]

Options:
      --local  Show the local relay writer and supervisor
      --json   Emit structured relay policy and state
  -h, --help   Print help
```

## tm app relay writer

```text
Start, stop, or repair the local relay writer

Usage: tm app relay writer <COMMAND>

Commands:
  drop-unowned           Remove pending rows this machine cannot publish (rows owned by another machine), keeping every other queued row. The prior log is preserved
  rotate-sequence-epoch  Force a new sequence-numbering generation: discards the pending queue, restarts the edge's cursor for this machine, and rebuilds the projection from durable state. The prior log is preserved first
  start
  stop
  help                   Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm app relay writer drop-unowned

```text
Remove pending rows this machine cannot publish (rows owned by another machine), keeping every other queued row. The prior log is preserved

Usage: tm app relay writer drop-unowned

Options:
  -h, --help  Print help
```

## tm app relay writer rotate-sequence-epoch

```text
Force a new sequence-numbering generation: discards the pending queue, restarts the edge's cursor for this machine, and rebuilds the projection from durable state. The prior log is preserved first

Usage: tm app relay writer rotate-sequence-epoch

Options:
  -h, --help  Print help
```

## tm app secret

```text
Print a password saved on the owner's phone once they approve it with Face ID.

The request arrives as a question in the app; approving seals the password to this one command, which prints it to stdout. A denial or timeout prints nothing and exits 1. Use it inline in a script: `echo "$(tm app secret studio-sudo)" | sudo -S ...`.

Usage: tm app secret [OPTIONS] <NAME>

Arguments:
  <NAME>
          The password's name as saved on the phone

Options:
      --reason <TEXT>
          Why the password is needed, shown with the request

      --timeout <SECONDS>
          Give up after this long

          [default: 300]

  -h, --help
          Print help (see a summary with '-h')
```

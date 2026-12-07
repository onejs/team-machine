---
title: "tm daemon"
description: "Run or supervise the local daemon (serve|api|install|restart|status|logs|uninstall)"
order: 6
---

```text
Run or supervise the local daemon (serve|api|install|restart|status|logs|uninstall)

Usage: tm daemon <COMMAND>

Commands:
  api                  Serve configured models through an OpenAI-compatible loopback API
  check                Validate this binary before changing the live daemon
  install              Write + load the supervised user service (replaces any manual `tm daemon serve`)
  logs                 Tail the daemon's stdout/stderr logs, spanning rotated generations
  mcp                  Serve Team Machine tools over MCP
  promotion-preflight  Check supervisor registration safety before replacing the daemon
  restart              Re-exec the daemon so it picks up a freshly built release binary
  serve                Run the daemon in the foreground (HTTP + WebSocket fanout)
  status               Show whether the daemon is loaded, its pid, and serve health
  tunnel               Manage a Cloudflare Tunnel (trycloudflare.com) for phone access
  uninstall            Stop + unload the daemon and remove its plist
  wait                 Wait for the supervisor to run this exact daemon build
  help                 Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm daemon api

```text
Serve configured models through an OpenAI-compatible loopback API

Usage: tm daemon api [OPTIONS]

Options:
      --bind <BIND>
          Loopback IP address to bind [default: 127.0.0.1]
      --port <PORT>
          TCP port; 0 chooses a free port [default: 8787]
      --config-cwd <PATH>
          Directory whose Team Machine configuration supplies profiles and groups
      --idle-timeout-seconds <IDLE_TIMEOUT_SECONDS>
          Stop an inactive model conversation after this many seconds [default: 1800]
      --turn-timeout-seconds <TURN_TIMEOUT_SECONDS>
          Fail a model turn after this many seconds [default: 600]
      --account <ACCOUNT>
          Account selector the run admits once per provider: active, project, or a configured account name
      --account-strategy <STRATEGY>
          Account routing strategy for run admission: fixed, preferred_then_fallback, round_robin, least_used, manual
      --account-pool <A,B>
          Ordered fallback/load-balancing pool for run admission
  -h, --help
          Print help
```

## tm daemon check

```text
Validate this binary before changing the live daemon

Usage: tm daemon check [OPTIONS]

Options:
      --expected-sha <EXPECTED_SHA>  Require the binary to contain this exact Git SHA
  -h, --help                         Print help
```

## tm daemon install

```text
Write + load the supervised user service (replaces any manual `tm daemon serve`)

Usage: tm daemon install [OPTIONS]

Options:
      --port <PORT>  TCP port (default: keep existing, else 7777)
      --bind <BIND>  Bind address/interface. Non-loopback (e.g. 0.0.0.0) reaches phones/other machines + requires a token (default: keep existing, else 127.0.0.1)
      --token <HEX>  Bearer token. Kept from the existing service definition if omitted; auto-generated for a non-loopback bind
  -h, --help         Print help
```

## tm daemon logs

```text
Tail the daemon's stdout/stderr logs, spanning rotated generations

Usage: tm daemon logs [OPTIONS]

Options:
  -f, --follow         Follow the logs, retrying across rotation (tail -F)
  -n, --lines <LINES>  Lines of history to show per stream; the shortfall after a rotation comes from the rotated file [default: 50]
  -h, --help           Print help
```

## tm daemon mcp

```text
Serve Team Machine tools over MCP

Usage: tm daemon mcp [OPTIONS]

Options:
      --http [<PORT>]  Listen on loopback HTTP instead of using stdin and stdout
  -h, --help           Print help
```

## tm daemon promotion-preflight

```text
Check supervisor registration safety before replacing the daemon

Usage: tm daemon promotion-preflight [OPTIONS]

Options:
      --json
  -h, --help  Print help
```

## tm daemon restart

```text
Re-exec the daemon so it picks up a freshly built release binary

Usage: tm daemon restart [OPTIONS]

Options:
      --promote <STAGED> <INSTALLED>  Rename STAGED over INSTALLED just before the daemon stops, so the CLI and its daemon change together; repeatable
  -h, --help                          Print help
```

## tm daemon serve

```text
Run the daemon in the foreground (HTTP + WebSocket fanout)

Usage: tm daemon serve [OPTIONS]

Options:
      --bind <BIND>  Bind address (interface or IP) [default: 127.0.0.1]
      --port <PORT>  TCP port [default: 7777]
      --token <HEX>  Bearer token required on every request. Required when --bind is not loopback.
      --isolated     Run against an explicit temporary TM_HOME without requiring landed build provenance
  -h, --help         Print help
```

## tm daemon status

```text
Show whether the daemon is loaded, its pid, and serve health

Usage: tm daemon status

Options:
  -h, --help  Print help
```

## tm daemon tunnel

```text
Manage a Cloudflare Tunnel (trycloudflare.com) for phone access

Usage: tm daemon tunnel <COMMAND>

Commands:
  logs    Show tunnel logs
  setup   Configure tunnel settings
  start   Start the Cloudflare Tunnel
  status  Show tunnel status
  stop    Stop the Cloudflare Tunnel
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm daemon tunnel logs

```text
Show tunnel logs

Usage: tm daemon tunnel logs [OPTIONS]

Options:
  -f, --follow         Follow the logs
  -n, --lines <LINES>  Lines of history [default: 50]
  -h, --help           Print help
```

## tm daemon tunnel setup

```text
Configure tunnel settings

Usage: tm daemon tunnel setup <COMMAND>

Commands:
  auto-start  Enable/disable auto-start on daemon boot
  cloudflare  Configure cloudflare tunnel type and credentials
  pin         Set the PIN (6-128 alphanumeric chars)
  public-url  Set the stable public HTTPS URL `tm app connect` advertises (omit to clear)
  show        Show current tunnel config
  help        Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm daemon tunnel setup auto-start

```text
Enable/disable auto-start on daemon boot

Usage: tm daemon tunnel setup auto-start <yes|no>

Arguments:
  <yes|no>

Options:
  -h, --help  Print help
```

## tm daemon tunnel setup cloudflare

```text
Configure cloudflare tunnel type and credentials

Usage: tm daemon tunnel setup cloudflare [OPTIONS]

Options:
      --cf-type <quick|named>      Tunnel type. Defaults to named when provisioning args are present, else quick
      --domain <DOMAIN>            Cloudflare zone domain, such as example.com
      --account <ACCOUNT_ID>       Cloudflare account ID (inferred from --domain when omitted)
      --tunnel-name <TUNNEL_NAME>  Tunnel name (default: team-machine-<hostname>)
      --hostname <HOSTNAME>        Stable hostname (default: team-machine.<domain>)
      --tunnel-id <UUID>           Adopt an already-provisioned tunnel by UUID instead of creating one
      --credentials-file <PATH>    Credentials JSON for --tunnel-id (default: ~/.cloudflared/<uuid>.json)
  -h, --help                       Print help
```

## tm daemon tunnel setup pin

```text
Set the PIN (6-128 alphanumeric chars)

Usage: tm daemon tunnel setup pin <PIN>

Arguments:
  <PIN>

Options:
  -h, --help  Print help
```

## tm daemon tunnel setup public-url

```text
Set the stable public HTTPS URL `tm app connect` advertises (omit to clear)

Usage: tm daemon tunnel setup public-url [https://host]

Arguments:
  [https://host]

Options:
  -h, --help  Print help
```

## tm daemon tunnel setup show

```text
Show current tunnel config

Usage: tm daemon tunnel setup show

Options:
  -h, --help  Print help
```

## tm daemon tunnel start

```text
Start the Cloudflare Tunnel

Usage: tm daemon tunnel start

Options:
  -h, --help  Print help
```

## tm daemon tunnel status

```text
Show tunnel status

Usage: tm daemon tunnel status [OPTIONS]

Options:
      --json  JSON output
  -h, --help  Print help
```

## tm daemon tunnel stop

```text
Stop the Cloudflare Tunnel

Usage: tm daemon tunnel stop

Options:
  -h, --help  Print help
```

## tm daemon uninstall

```text
Stop + unload the daemon and remove its plist

Usage: tm daemon uninstall

Options:
  -h, --help  Print help
```

## tm daemon wait

```text
Wait for the supervisor to run this exact daemon build

Usage: tm daemon wait [OPTIONS]

Options:
      --idle-timeout <IDLE_TIMEOUT>  Seconds of NO published boot progress before calling the daemon wedged. Not a budget for the whole boot: a daemon rehydrating a large durable store keeps its patience while it keeps working [default: 45]
  -h, --help                         Print help
```

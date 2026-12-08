---
title: Reach your phone away from home
description: Three ways to keep the phone app connected when you leave your own network.
order: 3
---

On your home network, `tm app connect` is enough. Away from home, the phone needs another path to your daemon.

## Tailscale

If both devices are on a Tailscale network, advertise that address:

```sh
tm app connect --tailnet
```

Scan the QR code on the phone.

## A Cloudflare tunnel

`tm daemon tunnel` opens a Cloudflare tunnel to the daemon.

```sh
tm daemon tunnel start
tm daemon tunnel status
tm app connect
```

By default this is a quick tunnel on `trycloudflare.com`, with a new address each time. For a fixed address on your own domain, create a tunnel with `cloudflared tunnel create` and `cloudflared tunnel route dns`, then point Team Machine at it (credentials default to `~/.cloudflared/<uuid>.json`):

```sh
tm daemon tunnel setup cloudflare --tunnel-id <uuid> --hostname tm.example.com
tm daemon tunnel setup auto-start yes
```

`tm daemon tunnel setup public-url https://host` sets the address that `tm app connect` advertises. `tm daemon tunnel setup pin <PIN>` sets a PIN, 6 to 128 letters and digits.

Remote pairing is closed by default. To pair your phone, open a 15-minute window:

```sh
tm app relay pair open
```

While the window is open, the designated phone pairs as soon as it registers, and any other device is still refused. The window closes when a device pairs, or early with `tm app relay pair close`.

A device that registers without an open window waits as a pending request. Compare the fingerprint on screen with the one on the phone, then trust or reject it:

```sh
tm app relay device approve <request-id>
tm app relay device deny <request-id>
```

## Self-hosted Cloudflare Workers sync relay

The relay runs on your own Cloudflare account using Workers and Durable Objects (`gui/server/wrangler.cloud.toml`). Session history, project names, tasks and commands are encrypted on your machines (`XChaCha20-Poly1305`) before they leave, so Cloudflare routes the sync without reading it. The relay is off until you turn it on. See [relay and security](/advanced/relay-and-security).

```sh
tm app relay on
tm app relay status
```

## Stop a tunnel

```sh
tm daemon tunnel stop
```

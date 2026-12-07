# Team Machine Cloud beta

This beta runs one authenticated Orez sync Durable Object and one encryption-enrollment Durable Object per Team Machine network. History, project names, and task payload columns are encrypted by Orez before `/push`; the Worker stores opaque `orez-e1` envelopes and enrolled clients decrypt `/pull` responses locally. Machine leases, session routes, and encrypted commands are ordinary Zero rows in that same sync namespace. There is no parallel command poller or Coordinator Durable Object.

Command payloads use XChaCha20-Poly1305 with a key derived from the enrolled
network content key. Network, epoch, authenticated issue/expiry times, command,
device, machine, session, and command kind are associated data. Cloudflare can
route a command but cannot read, alter, or resurrect it after its authenticated
expiry.

The route's machine public key is discovery metadata, not a trust anchor. A
device accepts it for direct-data key agreement only when it matches the
coordinator-signed fleet registry rooted in the X25519 and Ed25519 keys pinned
from the physical `tm app connect` QR. A missing pin, invalid fleet signature,
or identity mismatch fails closed. The edge cannot re-pin a device.

The repository pins the published `orez@0.7.4` release. Cloudflare account
credentials stay in the ignored owner-only `gui/.env`; deployment remains an
explicit operator action.

## Worker credentials

Set `TM_BETA_TOKENS` as a Wrangler secret containing a JSON array. Each token is at least 32 characters and is bound to one network and device.

```json
[
  {
    "token": "<device enrollment token>",
    "networkID": "<network id>",
    "deviceID": "<machine id>",
    "role": "approver"
  },
  {
    "token": "<writer token>",
    "networkID": "<network id>",
    "deviceID": "<machine id>",
    "sourceID": "<machine id>",
    "codecID": "<manifest codec id>",
    "role": "machine-writer"
  },
  {
    "token": "<phone token>",
    "networkID": "<network id>",
    "deviceID": "<phone device id>",
    "role": "device"
  }
]
```

The first `approver` enrollment bootstraps epoch 1. After it proves possession,
it can wrap the current content key to pending devices. A `machine-writer`
token cannot enroll, approve, fetch a wrapped key, or read synchronized history.
It uploads only rows owned by its bound `sourceID`; encrypted command rows
additionally enforce addressed machine ownership. Device tokens resolve routes
and enqueue encrypted commands.
Authentication and the credential's network binding are checked before a
Durable Object namespace is selected.

`ADMIN_KEY` enables arbitrary operator SQL and must not remain installed while
personal data is connected. `cloud:prove-deployed` installs the bootstrap
operator key immediately before its storage inspection and deletes it in a
`finally` block. A failed deletion fails the command and must be resolved before
personal data is connected.

## Provision the fleet coordinator

Provision from the federation coordinator's Team Machine state root:

```sh
cd gui
TM_CLOUD_TUNNEL_ORIGIN='https://<coordinator tunnel hostname>' \
bun run cloud:provision-beta
```

The command derives the cloud network ID from the coordinator machine identity,
using the same `net-<sha256(machine-id)[..16]>` rule as the Rust federation
runtime. The encrypted Zero namespace and every signed fleet membership
snapshot therefore name the same network. It creates fresh bound credentials,
installs the Worker token registry, enrolls the coordinator key, and writes the
owner-only bootstrap and writer configuration.

## Add and enroll a machine writer

The machine must already have the dedicated X25519 key in its Team Machine state
root, which `tm machine network join` creates. On the operator machine, extend the
existing bootstrap registry and create an owner-only enrollment bundle:

```sh
cd gui
TM_CLOUD_MACHINE_ID='<machine id>' \
TM_CLOUD_TUNNEL_ORIGIN='https://<machine tunnel hostname>' \
TM_CLOUD_MACHINE_BUNDLE='/absolute/owner-only/enrollment.json' \
bun run cloud:add-beta-machine
```

Copy that file to the same absolute owner-only path on the target machine, then
consume it:

```sh
cd gui
TM_HOME='/absolute/team-machine-state' \
TM_CLOUD_ENROLLMENT_BUNDLE='/absolute/owner-only/enrollment.json' \
bun run cloud:enroll-machine
```

The command enrolls or resumes the same machine key, fetches and verifies its
HPKE-wrapped content key, acknowledges possession, then atomically writes
owner-only files beneath the selected Team Machine state root:

- `cloud-keyrings/<network-id>.json`
- `cloud-writer.json`
- `cloud-control/expected-phone.json`

The successful enrollment command deletes the transported bundle so the
participant does not retain the phone bearer. A failed enrollment leaves the
owner-only bundle in place for an exact retry.

Only the fleet coordinator retains `cloud-connect.json` for the
physical phone QR. A participant, identified by its `network.json`, deletes
that file after enrollment so it never stores the phone's edge bearer.

## Subscription shape

When cloud use resumes, do not subscribe every machine writer to the
fleet-wide active-session view. That view returns every active session, so each
writer re-materializes the whole result on a pull. This is not inherent to the
subscription model: keep the fleet view with the one UI or control-plane
consumer that needs it, and give writers narrow machine and point views. An
index cannot avoid reading rows that the fleet view asks to return.

Capability verification persists a nondecreasing clock high-water mark in
`cloud-control/<network-id>/capability.sqlite`. A backward system
clock change intentionally refuses every new proof. Correct the machine clock
and restart the cloud writer. If the stored value came from a bad future clock
and cannot safely be reached, stop the cloud writer, delete both
`capability.sqlite` and `grant-secret` in that network directory, then restart.
Rotating both files invalidates every outstanding grant before replay state is
reset; never delete the SQLite file alone.

For an established network, a new machine exits with `pending approval` until an active approver uploads its wrap. It never writes a cloud-writer configuration before the content key has been authenticated and the enrollment is active. Start the sidecar with `tm cloud writer start`; later daemon starts also supervise it. `tm cloud writer stop` keeps it stopped across daemon restarts without stopping the tunnel process. It also stops cloud route-lease renewal, so devices that discover the named tunnel through the cloud route need `tm cloud writer start` before the lease expires. The same fail-closed process uploads encrypted history, renews the machine lease, reconciles live and exited session routes, decrypts queued commands, applies them through the loopback daemon API, records applied command IDs in an owner-only ledger, and acknowledges the edge.

## Local validation

```sh
cd gui
bun run cloud:bundle
bun run cloud:prove
```

`cloud:prove` starts local Cloudflare workerd with SQLite Durable Object storage. It enrolls and retries a real machine-file provision, enrolls a second device through an active approver, runs the production machine controller to lease, publish a session route, pull, decrypt, apply, persist, and acknowledge a command, sends a stock Zero mutation through the Orez encrypted transport, inspects raw Durable Object SQLite ciphertext, pulls through Zero, and verifies the original plaintext is recovered only on enrolled clients. It also verifies the canary plaintext is absent from encoded HTTP bodies and Worker logs.

Before connecting real personal data, run `bun run cloud:prove-deployed`. It
sends synthetic rows through the production Zero
client and encrypted HTTP transport, recovers them through Zero, confirms the
Durable Object stores ciphertext through the admin SQL surface, and removes the
synthetic rows. It uses a dedicated source and writer token, never loads the
daemon outbox, and never uploads real session data. The command owns the bounded
`ADMIN_KEY` install/delete lifecycle; verify its final deletion succeeds.
Do not run this proof after personal data is connected: a power loss or SIGKILL
between the temporary admin-secret install and its `finally` cleanup would
leave the admin SQL credential live.

## Deployment

Cloudflare deployment credentials are declared in `src/env.ts` and loaded from
the ignored, owner-only `gui/.env` file. Deploy through the validated env
entrypoint:

```sh
cd gui
bun run cloud:deploy
```

The command refuses to run unless both `CLOUDFLARE_ACCOUNT_ID` and
`CLOUDFLARE_API_TOKEN` are present. The production configuration disables the
duplicate `workers.dev` route.

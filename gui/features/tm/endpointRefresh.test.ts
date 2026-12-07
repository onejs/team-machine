import { afterEach, describe, expect, it } from 'bun:test'
import { TeamMachineClient } from './api'
import type { ApiFleetEndpoints } from './api'
import {
  applyEndpointsToProfile,
  parseMachineEndpoints,
  refreshConnectionEndpoints,
  refreshTunnelCredentials,
} from './endpointRefresh'
import {
  MAX_FLEET_ENDPOINT_MACHINES,
  parseFleetEndpoints,
} from './fleetEndpoints'
import {
  loadConnectionProfile,
  saveConnectionProfile,
  type ConnectionProfile,
} from './connectionProfile'
import { encodeBase64URL } from './encryption/encoding'
import { fingerprintPublicKey } from './encryption/enrollmentCrypto'

const machinePublicKey = new Uint8Array(32).fill(11)
const pinnedMachineKey = {
  version: 1 as const,
  machine_id: 'mc-pro',
  public_key: encodeBase64URL(machinePublicKey),
  key_fingerprint: fingerprintPublicKey(machinePublicKey),
}

const endpoints = (over: Record<string, unknown> = {}) => ({
  version: 1,
  machine_id: 'mc-pro',
  name: 'primary-128',
  urls: ['http://100.64.0.11:7777', 'http://host-alpha.example.invalid:7777'],
  refreshed_at: 1785220258,
  ...over,
})

const fleetEndpoints = (over: Record<string, unknown> = {}) => ({
  version: 1,
  refreshed_at: 1788999999,
  coordinator_machine_id: 'mc-pro',
  machines: [
    {
      machine_id: 'mc-pro',
      label: 'primary-128',
      role: 'coordinator',
      online: true,
      urls: ['http://100.64.0.11:7777'],
      refreshed_at: 1788999990,
      ignored_new_field: true,
    },
  ],
  ignored_new_field: true,
  ...over,
})

describe('parseFleetEndpoints', () => {
  it('accepts one machine, unknown fields, missing tunnels, and empty routes', () => {
    const parsed = parseFleetEndpoints(
      fleetEndpoints({
        machines: [{
          machine_id: 'mc-air',
          label: 'alpha-32',
          role: 'participant',
          online: true,
          urls: [],
          refreshed_at: 10,
          extra: 'ignored',
        }],
      }),
    )
    expect(parsed?.machines).toEqual([{
      machine_id: 'mc-air',
      label: 'alpha-32',
      role: 'participant',
      online: true,
      urls: [],
      tunnel_url: undefined,
      refreshed_at: 10,
    }])
  })

  // a field the phone does not act on must never be able to empty the catalog:
  // one `skip_serializing_if` on the Rust side would otherwise silently strand
  // every phone on single-machine behavior with nothing in the app to show it.
  it('keeps a machine whose liveness the coordinator did not state', () => {
    const parsed = parseFleetEndpoints(
      fleetEndpoints({
        machines: [{
          machine_id: 'mc-pro',
          label: 'primary-128',
          role: 'coordinator',
          urls: ['http://100.64.0.11:7777'],
          refreshed_at: 10,
        }],
      }),
    )
    expect(parsed?.machines).toHaveLength(1)
    expect(parsed?.machines[0]?.online).toBe(true)
  })

  it('keeps a catalog that names no coordinator id', () => {
    const { coordinator_machine_id: _ignored, ...withoutCoordinatorId } = fleetEndpoints()
    expect(parseFleetEndpoints(withoutCoordinatorId)?.machines).toHaveLength(1)
  })

  it('caps the whole catalog while retaining the coordinator', () => {
    const machines = Array.from({ length: MAX_FLEET_ENDPOINT_MACHINES + 4 }, (_, index) => ({
      machine_id: `mc-participant-${index}`,
      label: `participant-${index}`,
      role: 'participant',
      online: true,
      urls: [`http://participant-${index}:7777`],
      refreshed_at: index,
    }))
    machines.push({
      machine_id: 'mc-pro',
      label: 'primary-128',
      role: 'coordinator',
      online: true,
      urls: ['http://coordinator:7777'],
      refreshed_at: 0,
    })
    const parsed = parseFleetEndpoints(fleetEndpoints({ machines }))
    expect(parsed?.machines).toHaveLength(MAX_FLEET_ENDPOINT_MACHINES)
    expect(parsed?.machines[0]?.machine_id).toBe('mc-pro')
  })
})

describe('parseMachineEndpoints', () => {
  it('keeps only well-formed http origins', () => {
    const parsed = parseMachineEndpoints(
      endpoints({
        urls: [
          'http://100.64.0.11:7777',
          'http://host:7777/with/path',
          'ftp://host:7777',
          'http://user:pw@host:7777',
          'not a url',
          'https://ok.example.com',
        ],
      }),
    )
    expect(parsed?.urls).toEqual(['http://100.64.0.11:7777', 'https://ok.example.com'])
  })

  it('rejects a report with no usable route at all', () => {
    expect(parseMachineEndpoints(endpoints({ urls: [], tunnel_url: null }))).toBeNull()
    expect(parseMachineEndpoints(endpoints({ version: 2 }))).toBeNull()
    expect(parseMachineEndpoints(endpoints({ machine_id: '' }))).toBeNull()
  })
})

describe('applyEndpointsToProfile', () => {
  it('replaces a stale DHCP address with the one the machine reports now', () => {
    const saved: ConnectionProfile = {
      urls: ['http://192.168.12.231:7777'],
      token: 'deadbeef',
    }
    const next = applyEndpointsToProfile(saved, parseMachineEndpoints(endpoints())!)
    expect(next.kind).toBe('updated')
    if (next.kind !== 'updated') throw new Error('expected updated routes')
    expect(next.profile.urls).toEqual([
      'http://100.64.0.11:7777',
      'http://host-alpha.example.invalid:7777',
    ])
    // the dead lease is gone rather than lingering as a candidate to time out on
    expect(next.profile.urls).not.toContain('http://192.168.12.231:7777')
    // credentials are untouched by a reachability refresh
    expect(next.profile.token).toBe('deadbeef')
  })

  it('reports no change when the machine is where the profile already says', () => {
    const saved: ConnectionProfile = {
      urls: ['http://100.64.0.11:7777', 'http://host-alpha.example.invalid:7777'],
      token: 'deadbeef',
    }
    expect(applyEndpointsToProfile(saved, parseMachineEndpoints(endpoints())!).kind).toBe(
      'unchanged',
    )
  })

  it('learns a tunnel that came up after pairing, and drops one that went away', () => {
    const saved: ConnectionProfile = { urls: ['http://100.64.0.11:7777'], token: 't' }
    const gained = applyEndpointsToProfile(
      saved,
      parseMachineEndpoints(endpoints({ tunnel_url: 'https://tunnel-epsilon.example.invalid' }))!,
    )
    expect(gained.kind).toBe('updated')
    if (gained.kind !== 'updated') throw new Error('expected tunnel update')
    expect(gained.profile.tunnelUrl).toBe('https://tunnel-epsilon.example.invalid')

    const withTunnel: ConnectionProfile = {
      urls: ['http://100.64.0.11:7777'],
      token: 't',
      tunnelUrl: 'https://tunnel-epsilon.example.invalid',
      pin: '027164',
    }
    const lost = applyEndpointsToProfile(withTunnel, parseMachineEndpoints(endpoints())!)
    expect(lost.kind).toBe('updated')
    if (lost.kind !== 'updated') throw new Error('expected tunnel removal')
    expect(lost.profile.tunnelUrl).toBeUndefined()
    // the PIN survives. the daemon never reissues it, so dropping it here would
    // strand the tunnel permanently the next time it came back, recoverable only
    // by re-pairing. one slow probe through Cloudflare is enough to produce a
    // report with no tunnel in it, so this is reachable, not theoretical.
    expect(lost.profile.pin).toBe('027164')

    // and when the tunnel returns, that preserved PIN makes it immediately usable
    const returned = applyEndpointsToProfile(
      lost.profile,
      parseMachineEndpoints(endpoints({ tunnel_url: 'https://tunnel-epsilon.example.invalid' }))!,
    )
    expect(returned.kind).toBe('updated')
    if (returned.kind !== 'updated') throw new Error('expected tunnel return')
    expect(returned.profile.tunnelUrl).toBe('https://tunnel-epsilon.example.invalid')
    expect(returned.profile.pin).toBe('027164')
  })

  it('refuses to rewrite routes for a machine the profile is not pinned to', () => {
    const saved: ConnectionProfile = {
      urls: ['http://192.168.12.231:7777'],
      token: 'deadbeef',
      machineEncryptionKey: pinnedMachineKey,
    }
    expect(applyEndpointsToProfile(saved, parseMachineEndpoints(endpoints())!).kind).toBe('updated')
    expect(
      applyEndpointsToProfile(saved, parseMachineEndpoints(endpoints({ machine_id: 'mc-other' }))!),
    ).toEqual({ kind: 'rejected', reason: 'machine_mismatch' })
  })

  it('rejects unauthenticated direct routes when no profile exists', () => {
    const next = applyEndpointsToProfile(null, parseMachineEndpoints(endpoints())!)
    expect(next).toEqual({ kind: 'rejected', reason: 'no_routes' })
  })

  it('does not teach a tunnel-only pairing unauthenticated direct routes', () => {
    const saved: ConnectionProfile = {
      urls: [],
      tunnelUrl: 'https://working-tunnel.example.com',
      pin: '027164',
      transport: 'auto',
    }
    const next = applyEndpointsToProfile(
      saved,
      parseMachineEndpoints(endpoints({ tunnel_url: saved.tunnelUrl }))!,
    )
    expect(next.kind).toBe('unchanged')
    if (next.kind === 'rejected') throw new Error('expected the tunnel route to remain usable')
    expect(next.profile.urls).toEqual([])
    expect(next.profile.tunnelUrl).toBe(saved.tunnelUrl)
  })
})

const stored = new Map<string, string>()
;(globalThis as { window?: unknown }).window = {
  localStorage: {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => void stored.set(key, value),
    removeItem: (key: string) => void stored.delete(key),
  },
}

afterEach(() => {
  stored.clear()
})

function clientReturning(value: unknown) {
  const client = new TeamMachineClient({ baseUrl: 'https://working-tunnel.example.com', pin: '1' })
  client.endpoints = async () => value as ReturnType<typeof endpoints>
  client.fleetEndpoints = async () => {
    throw new Error('404')
  }
  return client
}

describe('refreshConnectionEndpoints', () => {
  it('persists a valid fleet catalog beside the existing profile', async () => {
    const saved: ConnectionProfile = {
      urls: ['http://100.64.0.11:7777'],
      token: 'deadbeef',
    }
    saveConnectionProfile(saved)
    const client = clientReturning(endpoints())
    client.fleetEndpoints = async () => fleetEndpoints() as ApiFleetEndpoints

    const refreshed = await refreshConnectionEndpoints(client, { reportErrors: true })

    expect(refreshed?.fleetEndpoints?.machines[0]?.role).toBe('coordinator')
    expect(loadConnectionProfile()?.fleetEndpoints?.machines[0]?.label).toBe('primary-128')
  })

  it('keeps connecting when an older daemon has no fleet route', async () => {
    const saved: ConnectionProfile = {
      urls: ['http://100.64.0.11:7777'],
      token: 'deadbeef',
    }
    saveConnectionProfile(saved)

    const refreshed = await refreshConnectionEndpoints(clientReturning(endpoints()), {
      reportErrors: true,
    })

    expect(refreshed?.urls).toEqual(endpoints().urls)
    expect(refreshed?.fleetEndpoints).toBeUndefined()
  })

  it('returns the saved profile when the live report is already current', async () => {
    const saved: ConnectionProfile = {
      urls: ['http://100.64.0.11:7777', 'http://host-alpha.example.invalid:7777'],
      token: 'deadbeef',
    }
    saveConnectionProfile(saved)

    const refreshed = await refreshConnectionEndpoints(clientReturning(endpoints()), {
      reportErrors: true,
    })

    expect(refreshed).toEqual(saved)
    expect(loadConnectionProfile()).toEqual(saved)
  })

  it('persists replacement routes learned through a working carrier', async () => {
    saveConnectionProfile({
      urls: ['http://192.168.12.231:7777'],
      token: 'deadbeef',
      machineEncryptionKey: pinnedMachineKey,
    })

    const refreshed = await refreshConnectionEndpoints(clientReturning(endpoints()), {
      reportErrors: true,
    })

    expect(refreshed?.urls).toEqual([
      'http://100.64.0.11:7777',
      'http://host-alpha.example.invalid:7777',
    ])
    expect(loadConnectionProfile()?.urls).toEqual(refreshed?.urls)
  })

  it('carries an active direct bearer into an older saved profile', async () => {
    saveConnectionProfile({
      urls: ['http://192.168.12.231:7777'],
      machineEncryptionKey: pinnedMachineKey,
    })
    const client = new TeamMachineClient({
      baseUrl: 'http://192.168.12.231:7777',
      token: 'active-direct-bearer',
    })
    client.endpoints = async () => endpoints()
    client.fleetEndpoints = async () => {
      throw new Error('404')
    }

    const refreshed = await refreshConnectionEndpoints(client, { reportErrors: true })

    expect(refreshed?.token).toBe('active-direct-bearer')
    expect(refreshed?.urls).toEqual([
      'http://100.64.0.11:7777',
      'http://host-alpha.example.invalid:7777',
    ])
  })

  it('replaces a stale bearer and tunnel PIN when an unpinned direct client switches daemons', async () => {
    saveConnectionProfile({
      urls: ['http://100.64.0.99:7777'],
      token: 'participant-bearer',
      tunnelUrl: 'https://participant.example.invalid',
      pin: 'participant-pin',
    })
    const client = new TeamMachineClient({
      baseUrl: 'http://100.64.0.11:7777',
      token: 'coordinator-bearer',
    })
    client.endpoints = async () => endpoints()
    client.fleetEndpoints = async () => fleetEndpoints() as ApiFleetEndpoints

    const refreshed = await refreshConnectionEndpoints(client, { reportErrors: true })

    expect(refreshed?.token).toBe('coordinator-bearer')
    expect(refreshed?.pin).toBeUndefined()
    expect(refreshed?.urls).toEqual([
      'http://100.64.0.11:7777',
      'http://host-alpha.example.invalid:7777',
    ])
    expect(loadConnectionProfile()?.token).toBe('coordinator-bearer')
    expect(loadConnectionProfile()?.pin).toBeUndefined()
  })

  it('keeps a live tunnel profile pinned to authenticated routes', async () => {
    const saved: ConnectionProfile = {
      urls: [],
      tunnelUrl: 'https://working-tunnel.example.com',
      pin: '1',
      machineEncryptionKey: pinnedMachineKey,
    }
    saveConnectionProfile(saved)

    const refreshed = await refreshConnectionEndpoints(
      clientReturning(endpoints({ tunnel_url: saved.tunnelUrl })),
      { reportErrors: true },
    )

    expect(refreshed?.urls).toEqual([])
    expect(loadConnectionProfile()).toEqual(saved)
  })

  it('surfaces a machine mismatch without overwriting the pairing', async () => {
    const saved: ConnectionProfile = {
      urls: ['http://192.168.12.231:7777'],
      machineEncryptionKey: pinnedMachineKey,
    }
    saveConnectionProfile(saved)

    await expect(
      refreshConnectionEndpoints(
        clientReturning(endpoints({ machine_id: 'mc-other' })),
        { reportErrors: true },
      ),
    ).rejects.toThrow('does not match this saved pairing')
    expect(loadConnectionProfile()).toEqual(saved)
  })

  // the catalog is the candidate list for the NEXT resolution, so a machine this
  // pairing just refused must not get to supply it. Same pin check, one field over.
  it('discards the catalog of a machine the profile is not pinned to', async () => {
    const saved: ConnectionProfile = {
      urls: ['http://192.168.12.231:7777'],
      token: 'deadbeef',
      machineEncryptionKey: pinnedMachineKey,
    }
    saveConnectionProfile(saved)
    const client = clientReturning(endpoints({ machine_id: 'mc-other' }))
    client.fleetEndpoints = async () => fleetEndpoints() as ApiFleetEndpoints

    const refreshed = await refreshConnectionEndpoints(client)

    expect(refreshed).toBeNull()
    expect(loadConnectionProfile()).toEqual(saved)
    expect(loadConnectionProfile()?.fleetEndpoints).toBeUndefined()
  })
})

// The gap that stranded the owner: `/api/endpoints` above reports a tunnel URL and
// never its PIN, and resolution needs both, so a phone paired while no tunnel was
// running could see the route forever and never be allowed to use it.
describe('refreshTunnelCredentials', () => {
  const completeLink =
    `agentbus://connect?v=2&t=deadbeef&u=http://100.64.0.1:7777` +
    `&x=https%3A%2F%2Ftunnel-charlie.example.invalid&p=445566&i=mc-pro&k=${pinnedMachineKey.public_key}`
  const answering = (link: string) => async () =>
    new Response(JSON.stringify({ version: 3, connection_url: link }), { status: 200 })
  const direct = {
    baseUrl: 'http://100.64.0.11:7777',
    token: 'deadbeef',
    transport: 'direct' as const,
  }

  it('learns a tunnel this pairing never carried', async () => {
    saveConnectionProfile({
      urls: ['http://100.64.0.11:7777'],
      token: 'deadbeef',
      machineEncryptionKey: pinnedMachineKey,
    })

    const next = await refreshTunnelCredentials({
      endpoint: direct,
      fetch: answering(completeLink) as unknown as typeof fetch,
    })

    expect(next?.tunnelUrl).toBe('https://tunnel-charlie.example.invalid')
    expect(next?.pin).toBe('445566')
    expect(loadConnectionProfile()?.pin).toBe('445566')
  })

  it('replaces a tunnel whose hostname and PIN both moved', async () => {
    saveConnectionProfile({
      urls: ['http://100.64.0.11:7777'],
      token: 'deadbeef',
      tunnelUrl: 'https://dead-quick-tunnel.trycloudflare.com',
      pin: '000000',
      machineEncryptionKey: pinnedMachineKey,
    })

    const next = await refreshTunnelCredentials({
      endpoint: direct,
      fetch: answering(completeLink) as unknown as typeof fetch,
    })

    expect(next?.tunnelUrl).toBe('https://tunnel-charlie.example.invalid')
    expect(next?.pin).toBe('445566')
  })

  it('keeps route updates made while the tunnel credentials are in flight', async () => {
    saveConnectionProfile({ urls: [direct.baseUrl], token: direct.token })
    const response = Promise.withResolvers<Response>()
    const pending = refreshTunnelCredentials({
      endpoint: direct,
      fetch: (() => response.promise) as unknown as typeof fetch,
    })

    const client = new TeamMachineClient({ baseUrl: direct.baseUrl, token: direct.token })
    client.endpoints = async () => endpoints()
    client.fleetEndpoints = async () => fleetEndpoints() as ApiFleetEndpoints
    const refreshed = await refreshConnectionEndpoints(client, { reportErrors: true })
    response.resolve(await answering(completeLink)())
    await pending

    if (!refreshed) throw new Error('expected refreshed routes')
    expect(loadConnectionProfile()).toEqual({
      ...refreshed,
      tunnelUrl: 'https://tunnel-charlie.example.invalid',
      pin: '445566',
    })
  })

  it('drops tunnel credentials from the daemon the app switched away from', async () => {
    saveConnectionProfile({ urls: [direct.baseUrl], token: direct.token })
    const response = Promise.withResolvers<Response>()
    const pending = refreshTunnelCredentials({
      endpoint: direct,
      fetch: (() => response.promise) as unknown as typeof fetch,
    })

    const next = { urls: ['http://100.64.0.22:7777'], token: 'new-bearer' }
    saveConnectionProfile(next)
    response.resolve(await answering(completeLink)())

    expect(await pending).toBeNull()
    expect(loadConnectionProfile()).toEqual(next)
  })

  it('refuses a profile anchored to a different machine', async () => {
    const saved: ConnectionProfile = {
      urls: ['http://100.64.0.11:7777'],
      token: 'deadbeef',
      machineEncryptionKey: pinnedMachineKey,
    }
    saveConnectionProfile(saved)

    const next = await refreshTunnelCredentials({
      endpoint: direct,
      fetch: answering(completeLink.replace('i=mc-pro', 'i=mc-other')) as unknown as typeof fetch,
    })

    expect(next).toBe(null)
    expect(loadConnectionProfile()).toEqual(saved)
  })

  it('never asks over the tunnel, which the daemon refuses for pairing reads', async () => {
    saveConnectionProfile({
      urls: ['http://100.64.0.11:7777'],
      token: 'deadbeef',
      machineEncryptionKey: pinnedMachineKey,
    })
    let asked = false

    const next = await refreshTunnelCredentials({
      endpoint: {
        baseUrl: 'https://dead-quick-tunnel.trycloudflare.com',
        pin: '000000',
        transport: 'tunnel',
      },
      fetch: (async () => {
        asked = true
        return new Response('{}', { status: 200 })
      }) as unknown as typeof fetch,
    })

    expect(asked).toBe(false)
    expect(next).toBe(null)
  })

  it('leaves the saved pairing alone when the machine runs no tunnel', async () => {
    const saved: ConnectionProfile = {
      urls: ['http://100.64.0.11:7777'],
      token: 'deadbeef',
      tunnelUrl: 'https://tunnel-charlie.example.invalid',
      pin: '445566',
      machineEncryptionKey: pinnedMachineKey,
    }
    saveConnectionProfile(saved)

    const next = await refreshTunnelCredentials({
      endpoint: direct,
      fetch: answering(
        `agentbus://connect?v=2&t=deadbeef&u=http://100.64.0.1:7777&i=mc-pro&k=${pinnedMachineKey.public_key}`,
      ) as unknown as typeof fetch,
    })

    expect(next).toBe(null)
    expect(loadConnectionProfile()).toEqual(saved)
  })
})

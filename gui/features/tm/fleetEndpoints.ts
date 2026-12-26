import type { ApiFleetEndpointMachine, ApiFleetEndpoints } from './api'
export type { ApiFleetEndpointMachine, ApiFleetEndpoints }

export const MAX_ENDPOINT_URLS_PER_MACHINE = 8
export const MAX_FLEET_ENDPOINT_MACHINES = 16

export function isHttpOrigin(value: string): boolean {
  try {
    const url = new URL(value)
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return false
    if (url.username || url.password || url.search || url.hash) return false
    return url.pathname === '/' || url.pathname === ''
  } catch {
    return false
  }
}

export function normalizeEndpointUrl(value: string): string {
  const trimmed = value.trim()
  if (!trimmed) return ''
  try {
    const parsed = new URL(trimmed)
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return parsed.origin.toLowerCase()
    }
  } catch {}
  return trimmed.replace(/\/+$/, '').toLowerCase()
}

export function compareFleetEndpointMachines(
  a: Pick<ApiFleetEndpointMachine, 'role' | 'refreshed_at'>,
  b: Pick<ApiFleetEndpointMachine, 'role' | 'refreshed_at'>,
): number {
  if (a.role !== b.role) return a.role === 'coordinator' ? -1 : 1
  return b.refreshed_at - a.refreshed_at
}

export function parseFleetEndpoints(value: unknown): ApiFleetEndpoints | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return null
  const record = value as Record<string, unknown>
  if (record.version !== 1) return null
  if (!Array.isArray(record.machines)) return null

  const machines: ApiFleetEndpointMachine[] = []
  for (const value of record.machines) {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) continue
    const machine = value as Record<string, unknown>
    if (typeof machine.machine_id !== 'string' || !machine.machine_id) continue
    if (machine.role !== 'coordinator' && machine.role !== 'participant') continue
    const urls = Array.isArray(machine.urls)
      ? machine.urls
          .filter((url): url is string => typeof url === 'string' && isHttpOrigin(url))
          .slice(0, MAX_ENDPOINT_URLS_PER_MACHINE)
      : []
    const tunnelUrl =
      typeof machine.tunnel_url === 'string' && isHttpOrigin(machine.tunnel_url)
        ? machine.tunnel_url
        : undefined
    machines.push({
      machine_id: machine.machine_id,
      label: typeof machine.label === 'string' ? machine.label : '',
      role: machine.role,
      // a machine whose liveness the coordinator did not state is treated as
      // usable. dropping the machine, or assuming it is down, would let one
      // omitted field on the Rust side empty the catalog silently — and a route
      // that might work still beats no route at all.
      online: typeof machine.online === 'boolean' ? machine.online : true,
      urls,
      tunnel_url: tunnelUrl,
      refreshed_at: typeof machine.refreshed_at === 'number' ? machine.refreshed_at : 0,
    })
  }

  machines.sort(compareFleetEndpointMachines)
  return {
    version: 1,
    refreshed_at: typeof record.refreshed_at === 'number' ? record.refreshed_at : 0,
    machines: machines.slice(0, MAX_FLEET_ENDPOINT_MACHINES),
  }
}

// the catalog keeps each machine's name on the network, which the name shown for it can differ from.
export function fleetMachineNamed(
  catalog: ApiFleetEndpoints | undefined,
  name: string,
): ApiFleetEndpointMachine | undefined {
  return catalog?.machines.find((machine) => machine.machine_id === name || machine.label === name)
}

// the tailnet address the paired fleet reports for a machine. a phone off the home
// network may not apply the tailnet's search domain to a short machine name, so
// screens connect to this address; the catalog comes from the pinned pairing.
export function fleetTailnetAddress(
  catalog: ApiFleetEndpoints | undefined,
  name: string,
): string | undefined {
  for (const url of fleetMachineNamed(catalog, name)?.urls ?? []) {
    const host = new URL(url).hostname
    const octets = host.split('.').map(Number)
    // tailscale assigns from the 100.64.0.0/10 shared address space
    if (octets.length === 4 && octets.every(Number.isInteger) && octets[0] === 100 && octets[1]! >= 64 && octets[1]! < 128)
      return host
  }
  return undefined
}

export function fleetMachineForUrl(
  catalog: ApiFleetEndpoints | undefined,
  value: string,
): ApiFleetEndpointMachine | undefined {
  const url = normalizeEndpointUrl(value)
  if (!url) return undefined
  return catalog?.machines.find(
    (machine) =>
      machine.urls.some((candidate) => normalizeEndpointUrl(candidate) === url) ||
      (machine.tunnel_url ? normalizeEndpointUrl(machine.tunnel_url) === url : false),
  )
}

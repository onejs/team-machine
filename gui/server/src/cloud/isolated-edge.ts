import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

// A throwaway Cloudflare edge for proofs and traces.
//
// Everything is per-run and disposable: a random scratch namespace id, random
// bearer tokens, a random port, and DO state in a temp directory that is
// deleted on stop. Nothing here can reach the user's real network, machine,
// phone, or any deployed Worker, because none of those names or credentials
// exist in this process.
//
// Extracted from workerd-proof.ts so the proof and the E2E trace share ONE
// bootstrap. A second copy of the wrangler spawn would drift, and the two would
// stop proving the same thing about the same edge.

export type IsolatedEdgeDevice = {
  readonly token: string
  readonly networkID: string
  readonly deviceID: string
  readonly sourceID?: string
  readonly codecID?: string
  readonly role: 'device' | 'machine-writer' | 'approver'
}

export type IsolatedEdge = {
  /** Base URL of the local workerd, without a namespace. */
  readonly baseURL: string
  /**
   * Namespace-scoped origin, `${baseURL}/${networkID}`.
   *
   * This normalizes through normalizeTeamMachineCloudNetworkOrigin to the scratch
   * networkID, which matters because sendPinnedCloudCommand re-checks
   * status.network_id against it.
   */
  readonly networkOrigin: string
  /** Alias of networkOrigin, kept for the existing proof's naming. */
  readonly origin: string
  /** The undecorated fetch, for callers that wrap it in a capturing fetch. */
  readonly realFetch: typeof fetch
  /** Scratch namespace, unique per run. */
  readonly networkID: string
  readonly adminKey: string
  /** Queries the Durable Object SQLite directly, for at-rest evidence. */
  adminSQL(query: string, params?: readonly unknown[]): Promise<readonly Record<string, unknown>[]>
  /** Captured process output, for the evidence artifact. */
  logs(): Promise<{ readonly stdout: string; readonly stderr: string }>
  stop(): Promise<void>
}

/**
 * Default startup deadline: readiness plus the first /health answer. A test
 * that boots an edge needs at least this budget, or a loaded runner's slow
 * boot fails as the test runner killing the worker mid-request instead of
 * as this deadline.
 */
export const ISOLATED_EDGE_STARTUP_MS = 30_000

export type IsolatedEdgeOptions = {
  /** Extra bearer identities to admit, beyond the caller's own. */
  readonly devices: readonly IsolatedEdgeDevice[]
  readonly networkID?: string
  readonly adminKey?: string
  readonly startupTimeoutMs?: number
  /** Bundled as CLOUD_WORKER_SOURCE_SHA so /cloud-manifest reports it. Absent in ordinary dev. */
  readonly sourceSHA?: string
  readonly commandStorageFormat?: "inline" | "reference"
  readonly stateDirectory?: string
}

/**
 * Boots a local workerd on a scratch namespace and waits for health.
 *
 * The caller owns `stop()`; it kills the process and removes internally created
 * state. A supplied state directory remains owned by the caller across restarts.
 */
export async function startIsolatedEdge(options: IsolatedEdgeOptions): Promise<IsolatedEdge> {
  const networkID = options.networkID ?? `scratch-${crypto.randomUUID()}`
  const adminKey = options.adminKey ?? `admin-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const wakeKey = `wake-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const stateRoot = options.stateDirectory ?? await mkdtemp(join(tmpdir(), 'team-machine-isolated-edge-'))

  const tokenRecords = JSON.stringify(
    options.devices.map((device) => ({
      token: device.token,
      networkID: device.networkID,
      deviceID: device.deviceID,
      ...(device.sourceID ? { sourceID: device.sourceID } : {}),
      ...(device.codecID ? { codecID: device.codecID } : {}),
      role: device.role,
    })),
  )

  // credentials go in an owner-only file, never in argv: `--var` puts every
  // token and the admin key in the process listing for any local user to read.
  const envFile = join(stateRoot, 'edge.env')
  await writeFile(envFile, wranglerEnvFile({ TM_BETA_TOKENS: tokenRecords, ADMIN_KEY: adminKey, WAKE_KEY: wakeKey, CLOUD_COMMAND_STORAGE_FORMAT: options.commandStorageFormat ?? "reference" }), {
    mode: 0o600,
  })

  const deadline = Date.now() + (options.startupTimeoutMs ?? ISOLATED_EDGE_STARTUP_MS)
  let reportReady!: (origin: string) => void
  const ready = new Promise<string>((resolve) => {
    reportReady = resolve
  })
  // use wrangler's ready API without CLI setup; workerd chooses its own free port.
  const server = Bun.spawn(['node', join(import.meta.dir, 'isolated-edge-worker.ts'), stateRoot, ...(options.sourceSHA ? [options.sourceSHA] : [])], {
    cwd: join(import.meta.dir, '../../..'),
    stdout: 'pipe',
    stderr: 'pipe',
    serialization: 'json',
    ipc(message) {
      if (
        message?.type === 'ready' && message.address === '127.0.0.1'
        && Number.isInteger(message.port) && message.port > 0 && message.port <= 65_535
      ) {
        reportReady(`http://${message.address}:${message.port}`)
      }
    },
  })

  // buffered as it streams, NOT awaited to completion: the streams only close
  // when the process exits, so awaiting them before stop() deadlocks. A caller
  // wants the logs while the edge is still up, to assert on them.
  const stdout = buffer(server.stdout)
  const stderr = buffer(server.stderr)
  const stop = async () => {
    if (server.exitCode === null) server.send({ type: 'stop' })
    await server.exited.catch(() => undefined)
    if (!options.stateDirectory) await rm(stateRoot, { recursive: true, force: true })
  }

  let timer: ReturnType<typeof setTimeout> | undefined
  let baseURL: string
  try {
    baseURL = await Promise.race([
      ready,
      server.exited.then((code) => {
        throw new Error(`isolated edge exited before readiness (${code}): ${stderr.text()}`)
      }),
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error('isolated edge did not report readiness')),
          Math.max(0, deadline - Date.now()),
        )
      }),
    ])
    const remaining = deadline - Date.now()
    if (remaining <= 0) throw new Error('isolated edge missed its startup deadline')
    const health = await fetch(`${baseURL}/health`, { signal: AbortSignal.timeout(remaining) })
    if (!health.ok) throw new Error(`isolated edge health failed (${health.status})`)
    const body = await health.json() as { ok?: boolean; service?: string }
    if (body.ok !== true || body.service !== 'agentbus-cloud-beta') {
      throw new Error('isolated edge reported unexpected health')
    }
  } catch (error) {
    // a failed boot must not leave a process or a state dir behind.
    await stop()
    throw error
  } finally {
    clearTimeout(timer)
  }

  const networkOrigin = `${baseURL}/${networkID}`
  return {
    baseURL,
    networkOrigin,
    origin: networkOrigin,
    realFetch: globalThis.fetch,
    networkID,
    adminKey,
    adminSQL: (query, params = []) => adminSQL(`${baseURL}/${networkID}`, adminKey, query, params),
    logs: async () => ({ stdout: stdout.text(), stderr: stderr.text() }),
    stop,
  }
}

/**
 * Renders `wrangler dev --env-file` content. Values are single-quoted because
 * the token registry is JSON and carries double quotes; a value containing a
 * single quote cannot be represented and is rejected rather than silently
 * truncated into a half-credential.
 */
export function wranglerEnvFile(values: Readonly<Record<string, string>>) {
  return `${Object.entries(values)
    .map(([key, value]) => {
      if (value.includes("'") || value.includes('\n')) {
        throw new Error(`wrangler env value ${key} cannot contain a quote or newline`)
      }
      return `${key}='${value}'`
    })
    .join('\n')}\n`
}

async function adminSQL(
  origin: string,
  adminKey: string,
  query: string,
  params: readonly unknown[],
): Promise<readonly Record<string, unknown>[]> {
  const response = await fetch(`${origin}/admin/sql`, {
    method: 'POST',
    // the admin endpoint takes its own header, not a bearer, and typed params
    headers: { 'content-type': 'application/json', 'x-admin-key': adminKey },
    body: JSON.stringify({
      query,
      params: params.map((value) => {
        if (typeof value === 'string') return { kind: 'text', value }
        if (typeof value === 'number' && Number.isInteger(value)) {
          return { kind: 'integer', value: String(value) }
        }
        if (typeof value === 'number') return { kind: 'real', value }
        if (value === null) return { kind: 'null' }
        throw new Error('unsupported isolated-edge SQL parameter')
      }),
    }),
  })
  if (!response.ok) {
    throw new Error(`admin sql failed (${response.status}): ${await response.text()}`)
  }
  return ((await response.json()) as { rows: Record<string, unknown>[] }).rows
}

/** Accumulates a stream in the background so it can be read at any time. */
function buffer(stream: ReadableStream<Uint8Array> | null) {
  const chunks: string[] = []
  if (stream) {
    void (async () => {
      const decoder = new TextDecoder()
      for await (const chunk of stream as unknown as AsyncIterable<Uint8Array>) {
        chunks.push(decoder.decode(chunk, { stream: true }))
      }
    })().catch(() => undefined)
  }
  return { text: () => chunks.join('') }
}

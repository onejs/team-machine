import type { FetchRequest } from '../types'
import { isSessionSocketFrame } from './sessionSocketProtocol'
import { decryptCloudCommandResult } from '../encryption/commandEnvelope'
import { encodeBase64URL } from '../encryption/encoding'
import { EnrollmentKeyring } from '../encryption/enrollmentKeyring'
import { encryptionRandomBytes } from '../encryption/random'
import {
  CAPABILITY_MAX_BODY_BYTES,
  capabilityRequestHeaders,
  capabilityWebSocketProtocols,
} from './capabilityCarrier'
import {
  requestContextV1,
  responseStreamID,
  socketDownStreamID,
  socketUpStreamID,
} from './capabilityContext'
import {
  CAPABILITY_REQUEST_MAX_PLAINTEXT_BYTES,
  CAPABILITY_REQUEST_STREAM_HEADER,
  CAPABILITY_RESPONSE_LENGTH_HEADER,
  CAPABILITY_STREAM_HEADER,
  decodeStreamDescriptorHeader,
  encodeStreamDescriptorHeader,
  parseCapabilityResponsePrelude,
  type CapabilityResponsePreludeV1,
} from './capabilityDataPlane'
import { parseCapabilityGrant, deviceSharedSecret, type CapabilityGrantV1 } from './capabilityGrant'
import {
  CAPABILITY_MAX_RECORD_BYTES,
  CapabilityRecordReader,
  concat,
  encodeRecord,
} from './capabilityRecords'
import { verifyPinnedMachineKey } from './capabilityRoute'
import { decodeCapabilityResponseFrame } from './capabilityResponseFrame'
import type { AssembledCloudTarget } from './cloudTargetAssembly'
import type { CloudControlPlane } from './cloudControlPlane'
import { sendPinnedCloudCommand } from './commandSend'
import { parseCloudCommandAcknowledgement } from './controlProtocol'
import {
  CAPABILITY_STREAM_MAX_CHUNK_BYTES,
  CapabilityStreamGuard,
  openCapabilityStream,
  parseCapabilityStreamDescriptor,
} from './streamFraming'
import { parseStrictJSON } from './strictJSON'
import {
  capabilityRequestPayload,
  isSessionCapabilityPurpose,
  type CapabilityRequestIntent,
} from './capabilityRequest'

const CAPABILITY_RESULT_DEADLINE_MS = 15_000
const CAPABILITY_RESPONSE_DEADLINE_MS = 5 * 60 * 1000
const CAPABILITY_RECORD_DEADLINE_MS = 10_000
const CAPABILITY_RESPONSE_MAX_BYTES = 8 * 1024 * 1024
const CAPABILITY_STREAMED_RESPONSE_MAX_BYTES = 256 * 1024 * 1024

export type PinnedCapabilityClient = {
  readonly expiresAtMs: number
  request(
    method: 'GET' | 'POST',
    path: string,
    query?: string,
    body?: Uint8Array,
    contentType?: string,
  ): Promise<{
    readonly prelude: CapabilityResponsePreludeV1
    readonly body: Uint8Array
  }>
  fetch(path: string, query?: string, signal?: AbortSignal): Promise<{
    readonly prelude: CapabilityResponsePreludeV1
    readonly body: Uint8Array
  }>
  fetchFromCarrier(
    carrierOrigin: string,
    path: string,
    signal: AbortSignal,
  ): Promise<{
    readonly prelude: CapabilityResponsePreludeV1
    readonly body: Uint8Array
  }>
  stream(
    method: 'GET' | 'POST',
    path: string,
    query: string,
    body: Uint8Array,
    contentType: string,
    sink: {
      readonly onPrelude: (prelude: CapabilityResponsePreludeV1) => void | Promise<void>
      readonly onChunk: (chunk: Uint8Array) => void | Promise<void>
    },
    callerAuthority?: string,
  ): Promise<{ readonly prelude: CapabilityResponsePreludeV1; readonly bodyLength: number }>
  openSessionSocket(path: string): CapabilitySessionSocket
  openSessionSocketFromCarrier(carrierOrigin: string, path: string): CapabilitySessionSocket
}

export type CapabilitySessionSocket = {
  readonly readyState: number
  onopen: (() => void) | null
  onmessage: ((event: { readonly data: string }) => void) | null
  onerror: ((error: unknown) => void) | null
  onclose: ((event: { readonly code: number; readonly reason: string }) => void) | null
  send(value: string): void
  close(code?: number, reason?: string): void
}

export async function createPinnedCapabilityClient(options: {
  readonly snapshot: AssembledCloudTarget
  readonly controlPlane: CloudControlPlane
  readonly sessionID?: string | null
  readonly machineID?: string
  readonly intent: CapabilityRequestIntent
  readonly carrierOrigin?: string
  readonly onTransportFailure?: (machineID: string) => void
  readonly fetch?: FetchRequest
  readonly signal?: AbortSignal
  readonly beforeMachineCommand?: (machineID: string) => Promise<void>
  readonly webSocket?: (url: string, protocols: readonly string[]) => WebSocket
  readonly now?: () => number
}): Promise<PinnedCapabilityClient> {
  const now = options.now ?? Date.now
  const request = options.fetch ?? globalThis.fetch
  const resultDeadline = now() + CAPABILITY_RESULT_DEADLINE_MS
  const { target } = options.snapshot
  const sessionID = options.sessionID ?? null
  const machineCapability = !isSessionCapabilityPurpose(options.intent.purpose)
  // fleet reads already carry the verified owner. session visibility in a
  // bounded projection is not required to request a session-scoped grant.
  const addressedSessionRead =
    (options.intent.purpose === 'session-read' || options.intent.purpose === 'conversation') &&
    sessionID !== null && !!options.machineID
  let machineID: string
  let tunnelOrigin: string
  let registryMachinePin: unknown
  let machineRoute: {
    readonly machine_id: string
    readonly machine_public_key: string
    readonly encryption_key_fingerprint: string
  }
  if (machineCapability || addressedSessionRead) {
    if ((!addressedSessionRead && sessionID !== null) || !options.machineID) {
      throw new Error('cloud machine capability requires one machine and no session')
    }
    const resolved = await options.controlPlane.resolveMachineRoute(options.machineID)
    if (resolved.route.machine_id !== options.machineID || !resolved.route.online) {
      throw new Error('cloud capability route is not live for the requested machine')
    }
    machineID = resolved.route.machine_id
    tunnelOrigin = options.carrierOrigin ?? resolved.route.tunnel_origin
    registryMachinePin = resolved.registryMachinePin
    machineRoute = resolved.route
  } else {
    if (!sessionID || options.machineID) {
      throw new Error('cloud session capability requires one session')
    }
    const resolved = await options.controlPlane.resolveSession(sessionID)
    if (
      resolved.route.session_id !== sessionID ||
      !resolved.route.online ||
      (options.intent.purpose === 'terminal' && resolved.route.state !== 'running')
    ) {
      throw new Error('cloud capability route is not live for the requested session')
    }
    machineID = resolved.route.machine_id
    tunnelOrigin = options.carrierOrigin ?? resolved.route.tunnel_origin
    registryMachinePin = resolved.registryMachinePin
    machineRoute = resolved.route
  }
  const machineKey = verifyPinnedMachineKey({ route: machineRoute, pinned: registryMachinePin })
  await options.beforeMachineCommand?.(machineID)

  const status = target.status
  if (status.state !== 'active') {
    throw new Error('cloud capability requires an active encryption enrollment')
  }
  const deviceKeys = await target.store.listDeviceKeys(status.recipient_device_id)
  const deviceKey = deviceKeys.find(
    (entry) =>
      entry.deviceID === status.recipient_device_id &&
      entry.keyFingerprint === status.recipient.key_fingerprint &&
      encodeBase64URL(entry.publicKey) === status.recipient.public_key,
  )
  if (!deviceKey || deviceKey.privateKey.byteLength !== 32) {
    throw new Error('cloud capability device key is unavailable')
  }

  const keyring = new EnrollmentKeyring()
  await keyring.hydrate(target.store, status.network_id, status.current_epoch)
  const contentKey = await keyring.get(status.current_epoch)
  if (!contentKey || contentKey.byteLength !== 32) {
    throw new Error(`cloud content key epoch ${status.current_epoch} is unavailable`)
  }

  const commandID = `cap:${now()}:${encodeBase64URL(encryptionRandomBytes(12))}`
  await sendPinnedCloudCommand({
    target,
    machineID,
    registryMachinePin,
    sessionID,
    kind: machineCapability ? 'machine-capability-request' : 'capability-request',
    payload: capabilityRequestPayload(options.intent, deviceKey.keyFingerprint),
    commandID,
    randomBytes: encryptionRandomBytes,
    enqueue: options.controlPlane.enqueue,
  })
  const command = await options.controlPlane.waitForCommand(commandID, resultDeadline)
  if (
    command.state !== 'applied' ||
    command.machine_id !== machineID ||
    (command.session_id ?? null) !== sessionID ||
    command.kind !== (machineCapability ? 'machine-capability-request' : 'capability-request') ||
    command.requesting_device_id !== status.recipient_device_id ||
    !command.acknowledgement
  ) {
    throw new Error('cloud capability request was rejected')
  }
  const acknowledgement = parseCloudCommandAcknowledgement(command.acknowledgement)
  if (
    acknowledgement.command_id !== commandID ||
    acknowledgement.status !== 'applied' ||
    !acknowledgement.result
  ) {
    throw new Error('cloud capability request was rejected')
  }
  const commandResult = acknowledgement.result
  if (
    commandResult.command_id !== commandID ||
    commandResult.machine_id !== machineID ||
    commandResult.recipient_device_id !== status.recipient_device_id ||
    commandResult.network_id !== status.network_id ||
    commandResult.epoch !== status.current_epoch
  ) {
    throw new Error('cloud capability result route mismatch')
  }
  const result = decryptCloudCommandResult({ envelope: commandResult, contentKey })
  if (!isRecord(result) || Object.keys(result).length !== 1 || !Object.hasOwn(result, 'grant')) {
    throw new Error('cloud capability result is invalid')
  }
  const grant = parseCapabilityGrant(result.grant)
  if (
    grant.network_id !== status.network_id ||
    grant.epoch !== status.current_epoch ||
    grant.machine_id !== machineID ||
    grant.session_id !== sessionID ||
    grant.device_key_fingerprint !== deviceKey.keyFingerprint ||
    grant.expires_at_ms <= now()
  ) {
    throw new Error('cloud capability grant context mismatch')
  }

  const sharedSecret = deviceSharedSecret({
    devicePrivateKey: deviceKey.privateKey,
    machineKey,
  })
  return Object.freeze({
    expiresAtMs: grant.expires_at_ms,
    request: (
      method: 'GET' | 'POST',
      path: string,
      query = '',
      body = new Uint8Array(),
      contentType = '',
    ) =>
      fetchCapabilityResponse({
        grant,
        devicePrivateKey: deviceKey.privateKey,
        machineKey,
        sharedSecret,
        tunnelOrigin,
        method,
        path,
        query,
        body,
        contentType,
        request,
        now,
        signal: options.signal,
        onTransportFailure: () => options.onTransportFailure?.(machineID),
      }),
    fetch: (path: string, query = '', signal = options.signal) =>
      fetchCapabilityResponse({
        grant,
        devicePrivateKey: deviceKey.privateKey,
        machineKey,
        sharedSecret,
        tunnelOrigin,
        method: 'GET',
        path,
        query,
        body: new Uint8Array(),
        contentType: '',
        request,
        now,
        signal,
        onTransportFailure: () => options.onTransportFailure?.(machineID),
      }),
    fetchFromCarrier: (carrierOrigin: string, path: string, signal: AbortSignal) =>
      fetchCapabilityResponse({
        grant,
        devicePrivateKey: deviceKey.privateKey,
        machineKey,
        sharedSecret,
        tunnelOrigin: carrierOrigin,
        method: 'GET',
        path,
        query: '',
        body: new Uint8Array(),
        contentType: '',
        request,
        now,
        signal,
        onTransportFailure: () => options.onTransportFailure?.(machineID),
      }),
    stream: (
      method: 'GET' | 'POST',
      path: string,
      query: string,
      body: Uint8Array,
      contentType: string,
      sink: Parameters<PinnedCapabilityClient['stream']>[5],
      callerAuthority?: string,
    ) =>
      fetchCapabilityResponseStream({
        grant,
        devicePrivateKey: deviceKey.privateKey,
        machineKey,
        sharedSecret,
        tunnelOrigin,
        method,
        path,
        query,
        body,
        contentType,
        request,
        now,
        signal: options.signal,
        sink,
        callerAuthority,
        maxResponseBytes: CAPABILITY_STREAMED_RESPONSE_MAX_BYTES,
        responseMode: 'streaming',
        onTransportFailure: () => options.onTransportFailure?.(machineID),
      }),
    openSessionSocket: (path: string) => {
      if (!['terminal', 'conversation'].includes(options.intent.purpose) || !sessionID) {
        throw new Error('capability purpose cannot open a session socket')
      }
      return openCapabilitySessionSocket({
        grant,
        devicePrivateKey: deviceKey.privateKey,
        machineKey,
        sharedSecret,
        tunnelOrigin,
        path,
        sessionID,
        now,
        webSocket: options.webSocket,
        onTransportFailure: () => options.onTransportFailure?.(machineID),
      })
    },
    openSessionSocketFromCarrier: (carrierOrigin: string, path: string) => {
      if (!['terminal', 'conversation'].includes(options.intent.purpose) || !sessionID) {
        throw new Error('capability purpose cannot open a session socket')
      }
      return openCapabilitySessionSocket({
        grant,
        devicePrivateKey: deviceKey.privateKey,
        machineKey,
        sharedSecret,
        tunnelOrigin: carrierOrigin,
        path,
        sessionID,
        now,
        webSocket: options.webSocket,
        onTransportFailure: () => options.onTransportFailure?.(machineID),
      })
    },
  })
}

function openCapabilitySessionSocket(options: {
  readonly grant: CapabilityGrantV1
  readonly devicePrivateKey: Uint8Array
  readonly machineKey: Parameters<typeof capabilityWebSocketProtocols>[0]['machineKey']
  readonly sharedSecret: Uint8Array
  readonly tunnelOrigin: string
  readonly path: string
  readonly sessionID: string
  readonly now: () => number
  readonly webSocket?: (url: string, protocols: readonly string[]) => WebSocket
  readonly onTransportFailure?: () => void
}): CapabilitySessionSocket {
  const conversation = options.grant.scope.path_prefix === `/api/sessions/${options.sessionID}/timeline`
  const offer = capabilityWebSocketProtocols({
    grant: options.grant,
    devicePrivateKey: options.devicePrivateKey,
    machineKey: options.machineKey,
    path: options.path,
    issuedAtMs: options.now(),
    randomBytes: encryptionRandomBytes,
  })
  const context = requestContextV1({
    grant: options.grant,
    proof: offer.proof,
    carrier: 'ws:agentbus.v1',
  })
  const outbound = openCapabilityStream({
    grant: options.grant,
    streamID: socketUpStreamID(context),
    direction: 'device-to-machine',
    sharedSecret: options.sharedSecret,
    randomBytes: encryptionRandomBytes,
  })
  const url = new URL(`${options.tunnelOrigin}${options.path}`)
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:'
  const transport = options.webSocket
    ? options.webSocket(url.toString(), offer.protocols)
    : new WebSocket(url.toString(), [...offer.protocols])
  transport.binaryType = 'arraybuffer'
  let decoder: ReturnType<CapabilityStreamGuard['openDecoder']> | undefined
  let records: CapabilityRecordReader | undefined
  let descriptorTimer: ReturnType<typeof setTimeout> | undefined
  let recordTimer: ReturnType<typeof setTimeout> | undefined
  let expiryTimer: ReturnType<typeof setTimeout> | undefined
  let closing = false
  let sawFinal = false
  const socket: CapabilitySessionSocket = {
    get readyState() {
      if (decoder) return transport.readyState
      return transport.readyState === WebSocket.CLOSED
        ? WebSocket.CLOSED
        : WebSocket.CONNECTING
    },
    onopen: null,
    onmessage: null,
    onerror: null,
    onclose: null,
    send(value) {
      if (!decoder || transport.readyState !== WebSocket.OPEN || closing) {
        throw new Error('capability session socket is not open')
      }
      const bytes = new TextEncoder().encode(value)
      transport.send(encodeRecord(outbound.encoder.encode(bytes, { final: false })))
    },
    close(code = 1000, reason = '') {
      if (closing) return
      closing = true
      if (transport.readyState === WebSocket.OPEN) {
        try {
          transport.send(
            encodeRecord(outbound.encoder.encode(new Uint8Array(), { final: true })),
          )
        } catch {}
      }
      transport.close(code, reason)
    },
  }
  const fail = (error: unknown) => {
    options.onTransportFailure?.()
    socket.onerror?.(error)
    closing = true
    transport.close(1008, 'invalid capability session stream')
  }
  const scheduleRecordDeadline = () => {
    if (recordTimer) clearTimeout(recordTimer)
    recordTimer = undefined
    const deadlineAtMs = records?.completionDeadlineAtMs
    if (deadlineAtMs === undefined) return
    recordTimer = setTimeout(
      () => fail(new Error('capability session record deadline expired')),
      Math.max(0, deadlineAtMs - options.now()),
    )
  }
  transport.onopen = () => {
    try {
      transport.send(JSON.stringify(outbound.descriptor))
      descriptorTimer = setTimeout(
        () => fail(new Error('capability session descriptor deadline expired')),
        5_000,
      )
      expiryTimer = setTimeout(
        () => fail(new Error('capability session grant expired')),
        Math.max(0, options.grant.expires_at_ms - options.now()),
      )
    } catch (error) {
      fail(error)
    }
  }
  transport.onmessage = (event) => {
    try {
      if (!decoder) {
        if (typeof event.data !== 'string') {
          throw new Error('capability session descriptor must be text')
        }
        const descriptor = parseCapabilityStreamDescriptor(parseStrictJSON(event.data))
        if (
          descriptor.stream_id !== socketDownStreamID(context) ||
          descriptor.direction !== 'machine-to-device'
        ) {
          throw new Error('capability session descriptor does not match its request')
        }
        decoder = new CapabilityStreamGuard().openDecoder({
          grant: options.grant,
          descriptor,
          sharedSecret: options.sharedSecret,
        })
        records = new CapabilityRecordReader({
          now: options.now,
          completionDeadlineMs: CAPABILITY_RECORD_DEADLINE_MS,
        })
        if (descriptorTimer) clearTimeout(descriptorTimer)
        descriptorTimer = undefined
        socket.onopen?.()
        return
      }
      if (!(event.data instanceof ArrayBuffer) || !records) {
        throw new Error('capability session record must be binary')
      }
      for (const frame of records.push(new Uint8Array(event.data))) {
        const decoded = decoder.decode(frame)
        if (sawFinal) throw new Error('capability session stream continued after final')
        sawFinal = decoded.final
        if (decoded.plaintext.byteLength > 0) {
          const text = new TextDecoder('utf-8', { fatal: true }).decode(decoded.plaintext)
          const value = parseStrictJSON(text)
          if (
            !isRecord(value) ||
            typeof value.type !== 'string' ||
            !isSessionSocketFrame(value.type, conversation) ||
            value.session_id !== options.sessionID
          ) {
            throw new Error('capability session message has invalid routing')
          }
          socket.onmessage?.({ data: text })
        }
      }
      scheduleRecordDeadline()
    } catch (error) {
      fail(error)
    }
  }
  transport.onerror = (error) => {
    if (!closing) options.onTransportFailure?.()
    socket.onerror?.(error)
  }
  transport.onclose = (event) => {
    if (descriptorTimer) clearTimeout(descriptorTimer)
    if (recordTimer) clearTimeout(recordTimer)
    if (expiryTimer) clearTimeout(expiryTimer)
    if (!closing) {
      options.onTransportFailure?.()
      try {
        records?.finish()
        decoder?.finish()
        if (decoder && !sawFinal) throw new Error('capability session stream was truncated')
      } catch (error) {
        socket.onerror?.(error)
      }
    }
    closing = true
    socket.onclose?.({ code: event.code, reason: event.reason })
  }
  return socket
}

async function fetchCapabilityResponse(options: {
  readonly grant: CapabilityGrantV1
  readonly devicePrivateKey: Uint8Array
  readonly machineKey: Parameters<typeof capabilityRequestHeaders>[0]['machineKey']
  readonly sharedSecret: Uint8Array
  readonly tunnelOrigin: string
  readonly method: 'GET' | 'POST'
  readonly path: string
  readonly query: string
  readonly body: Uint8Array
  readonly contentType: string
  readonly request: FetchRequest
  readonly now: () => number
  readonly signal?: AbortSignal
  readonly onTransportFailure?: () => void
}) {
  const chunks: Uint8Array[] = []
  const result = await fetchCapabilityResponseStream({
    ...options,
    maxResponseBytes: CAPABILITY_RESPONSE_MAX_BYTES,
    responseMode: 'buffered',
    sink: {
      onPrelude: () => {},
      onChunk: (chunk) => {
        chunks.push(chunk)
      },
    },
  })
  return { prelude: result.prelude, body: concat(chunks) }
}

async function fetchCapabilityResponseStream(options: {
  readonly grant: CapabilityGrantV1
  readonly devicePrivateKey: Uint8Array
  readonly machineKey: Parameters<typeof capabilityRequestHeaders>[0]['machineKey']
  readonly sharedSecret: Uint8Array
  readonly tunnelOrigin: string
  readonly method: 'GET' | 'POST'
  readonly path: string
  readonly query: string
  readonly body: Uint8Array
  readonly contentType: string
  readonly request: FetchRequest
  readonly now: () => number
  readonly signal?: AbortSignal
  readonly sink: {
    readonly onPrelude: (prelude: CapabilityResponsePreludeV1) => void | Promise<void>
    readonly onChunk: (chunk: Uint8Array) => void | Promise<void>
  }
  readonly maxResponseBytes: number
  readonly responseMode: 'buffered' | 'streaming'
  readonly callerAuthority?: string
  readonly onTransportFailure?: () => void
}): Promise<{ readonly prelude: CapabilityResponsePreludeV1; readonly bodyLength: number }> {
  if (!options.path.startsWith('/') || (options.query && !options.query.startsWith('?'))) {
    throw new Error('invalid capability request target')
  }
  if (options.now() >= options.grant.expires_at_ms) {
    throw new Error('cloud capability grant has expired')
  }
  if (options.body.byteLength > CAPABILITY_REQUEST_MAX_PLAINTEXT_BYTES) {
    throw new Error('capability request body is too large')
  }
  if (options.method === 'GET' && options.body.byteLength !== 0) {
    throw new Error('capability GET request body must be empty')
  }
  let wireBody = options.body
  let requestStreamDescriptor: string | undefined
  if (options.method === 'POST') {
    const stream = openCapabilityStream({
      grant: options.grant,
      streamID: `http-request:${encodeBase64URL(encryptionRandomBytes(12))}`,
      direction: 'device-to-machine',
      sharedSecret: options.sharedSecret,
      randomBytes: encryptionRandomBytes,
    })
    const records: Uint8Array[] = []
    if (options.body.byteLength === 0) {
      records.push(encodeRecord(stream.encoder.encode(new Uint8Array(), { final: true })))
    } else {
      for (
        let offset = 0;
        offset < options.body.byteLength;
        offset += CAPABILITY_STREAM_MAX_CHUNK_BYTES
      ) {
        const chunk = options.body.slice(
          offset,
          offset + CAPABILITY_STREAM_MAX_CHUNK_BYTES,
        )
        records.push(
          encodeRecord(
            stream.encoder.encode(chunk, {
              final: offset + chunk.byteLength === options.body.byteLength,
            }),
          ),
        )
      }
    }
    wireBody = concat(records)
    if (wireBody.byteLength > CAPABILITY_MAX_BODY_BYTES) {
      throw new Error('capability encrypted request body is too large')
    }
    requestStreamDescriptor = encodeStreamDescriptorHeader(stream.descriptor)
  }
  const signed = capabilityRequestHeaders({
    grant: options.grant,
    devicePrivateKey: options.devicePrivateKey,
    machineKey: options.machineKey,
    method: options.method,
    path: options.path,
    query: options.query,
    contentType: options.contentType,
    callerAuthority: options.callerAuthority,
    body: wireBody,
    issuedAtMs: options.now(),
    randomBytes: encryptionRandomBytes,
  })
  if (requestStreamDescriptor) {
    signed.headers[CAPABILITY_REQUEST_STREAM_HEADER] = requestStreamDescriptor
  }
  const abort = new AbortController()
  const abortFromCaller = () => abort.abort(options.signal?.reason)
  if (options.signal?.aborted) abortFromCaller()
  else options.signal?.addEventListener('abort', abortFromCaller, { once: true })
  const deadlineAtMs = Math.min(
    options.grant.expires_at_ms,
    options.now() + CAPABILITY_RESPONSE_DEADLINE_MS,
  )
  const deadline = setTimeout(() => abort.abort(), Math.max(0, deadlineAtMs - options.now()))
  let reader: ReadableStreamDefaultReader<Uint8Array> | undefined
  let completed = false
  try {
    const response = await options.request(
      `${options.tunnelOrigin}${options.path}${options.query}`,
      {
        method: options.method,
        headers: signed.headers,
        ...(options.method === 'POST'
          ? { body: wireBody as unknown as BodyInit }
          : {}),
        redirect: 'manual',
        signal: abort.signal,
      },
    )
    const rawDescriptor = response.headers.get(CAPABILITY_STREAM_HEADER)
    // a response without the descriptor never came from the peer's capability
    // handler: the tunnel edge or an older peer answered with a plain error
    if (!rawDescriptor) {
      throw new Error(
        `capability request was answered with HTTP ${response.status} instead of a capability stream; the peer or its tunnel edge is not serving capabilities`,
      )
    }
    const descriptor = decodeStreamDescriptorHeader(rawDescriptor)
    const expectedStreamID = responseStreamID(
      requestContextV1({ grant: options.grant, proof: signed.proof, carrier: 'http' }),
    )
    if (
      descriptor.stream_id !== expectedStreamID ||
      descriptor.direction !== 'machine-to-device'
    ) {
      throw new Error('capability response stream does not match its request')
    }
    if (options.responseMode === 'buffered') {
      const contentLength = response.headers.get(CAPABILITY_RESPONSE_LENGTH_HEADER)
      if (
        contentLength === null ||
        !/^(0|[1-9][0-9]{0,15})$/.test(contentLength) ||
        BigInt(contentLength) >
          BigInt(options.maxResponseBytes + 2 * CAPABILITY_MAX_RECORD_BYTES)
      ) {
        throw new Error('capability response is missing a bounded content length')
      }
    }
    const decoder = new CapabilityStreamGuard().openDecoder({
      grant: options.grant,
      descriptor,
      sharedSecret: options.sharedSecret,
    })
    const records = new CapabilityRecordReader({
      now: options.now,
      completionDeadlineMs: CAPABILITY_RECORD_DEADLINE_MS,
    })
    let prelude: CapabilityResponsePreludeV1 | undefined
    let bodyLength = 0
    let sawFinal = false
    const consume = async (value: Uint8Array) => {
      for (const frame of records.push(value)) {
        const result = decodeCapabilityResponseFrame(decoder, frame)
        const decoded = 'plaintext' in result ? result : await result
        if (abort.signal.aborted) throw abort.signal.reason
        if (!prelude) {
          if (decoded.final) throw new Error('capability response prelude cannot be final')
          prelude = parseCapabilityResponsePrelude(decoded.plaintext)
          await options.sink.onPrelude(prelude)
          continue
        }
        if (sawFinal) throw new Error('capability response contains records after final')
        bodyLength += decoded.plaintext.byteLength
        if (bodyLength > options.maxResponseBytes) {
          throw new Error('capability response body is too large')
        }
        if (decoded.plaintext.byteLength > 0) {
          await options.sink.onChunk(decoded.plaintext)
        }
        sawFinal = decoded.final
      }
    }
    if (options.responseMode === 'buffered') {
      await consume(new Uint8Array(await response.arrayBuffer()))
    } else {
      reader = response.body?.getReader()
      if (!reader) throw new Error('streaming capability response body is missing')
      for (;;) {
        const recordDeadline = records.completionDeadlineAtMs
        const readDeadline = Math.min(deadlineAtMs, recordDeadline ?? deadlineAtMs)
        const { done, value } = await readBefore(reader, readDeadline, options.now)
        if (done) break
        await consume(value)
      }
    }
    records.finish()
    decoder.finish()
    if (!prelude || !sawFinal) throw new Error('capability response is truncated')
    const expectedLength = prelude.headers['content-length']
    if (expectedLength !== undefined && BigInt(expectedLength) !== BigInt(bodyLength)) {
      throw new Error('capability response content length mismatch')
    }
    if ((prelude.status === 204 || prelude.status === 304) && bodyLength !== 0) {
      throw new Error('capability response status requires an empty body')
    }
    completed = true
    return { prelude, bodyLength }
  } catch (error) {
    if (!options.signal?.aborted) options.onTransportFailure?.()
    throw error
  } finally {
    options.signal?.removeEventListener('abort', abortFromCaller)
    clearTimeout(deadline)
    if (!completed) {
      abort.abort()
      await reader?.cancel().catch(() => undefined)
    }
  }
}

async function readBefore(
  reader: ReadableStreamDefaultReader<Uint8Array>,
  deadlineAtMs: number,
  now: () => number,
) {
  const remaining = deadlineAtMs - now()
  if (remaining <= 0) throw new Error('capability response record deadline expired')
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([
      reader.read(),
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error('capability response record deadline expired')),
          remaining,
        )
      }),
    ])
  } finally {
    if (timer) clearTimeout(timer)
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

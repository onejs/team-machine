export type SlackEnvelope = { type: string; body: unknown; ack: () => Promise<void> }
type SlackWebSocket = WebSocket & { ping(): void; terminate(): void }

export async function slackApi(token: string, method: string, body: object = {}, base = 'https://slack.com/api/'): Promise<any> {
  for (let attempt = 0; ; attempt++) {
    const response = await fetch(new URL(method, base), {
      method: 'POST', redirect: 'error', signal: AbortSignal.timeout(30_000),
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify(body),
    })
    if (response.status === 429 && attempt < 10) {
      const seconds = Number(response.headers.get('retry-after'))
      const delay = Number.isFinite(seconds) ? Math.max(seconds, 1) : 1
      await new Promise((resolve) => setTimeout(resolve, Math.min(delay * 1000, 2_147_483_647)))
      continue
    }
    if (!response.ok) throw new Error(`Slack ${method} failed (HTTP ${response.status})`)
    const result: unknown = await response.json()
    if (typeof result !== 'object' || result === null || Array.isArray(result) || !('ok' in result) || !result.ok) {
      throw new Error(`Slack ${method} failed`)
    }
    return result
  }
}

export class SlackSocket {
  private appToken: string
  private onEnvelope: (envelope: SlackEnvelope) => void | Promise<void>
  private onError: () => void
  private base?: string
  private stopped: boolean
  private active: boolean
  private ws?: SlackWebSocket
  private timer?: ReturnType<typeof setTimeout>
  private delay: number

  constructor(appToken: string, onEnvelope: (envelope: SlackEnvelope) => void | Promise<void>, onError = () => {}, base?: string) {
    this.appToken = appToken
    this.onEnvelope = onEnvelope
    this.onError = onError
    this.base = base
    this.stopped = true
    this.active = false
    this.ws = undefined
    this.timer = undefined
    this.delay = 1000
  }
  isActive() { return this.active }
  async start() {
    this.stopped = false
    try { await this.connect() } catch (error) { await this.disconnect(); throw error }
  }
  async connect() {
    const { url } = await slackApi(this.appToken, 'apps.connections.open', {}, this.base)
    if (this.stopped) return
    if (typeof url !== 'string') throw new Error('Slack socket URL missing')
    const socket = new WebSocket(url) as SlackWebSocket
    this.ws = socket
    await new Promise<void>((resolve, reject) => {
      let ready = false
      let lastPong = Date.now()
      let heartbeat: ReturnType<typeof setInterval>
      let serverHeartbeat: ReturnType<typeof setTimeout>
      socket.onopen = () => {
        heartbeat = setInterval(() => {
          if (Date.now() - lastPong > 15_000) { socket.terminate(); return }
          socket.ping()
        }, 5_000)
      }
      socket.addEventListener('pong', () => { lastPong = Date.now() })
      socket.addEventListener('ping', () => {
        clearTimeout(serverHeartbeat)
        serverHeartbeat = setTimeout(() => socket.terminate(), 30_000)
      })
      const timeout = setTimeout(() => { socket.close(); if (!ready) reject(new Error('Slack socket connection timed out')) }, 30_000)
      socket.onmessage = (event) => {
        let message
        try { message = JSON.parse(String(event.data)) } catch { return }
        if (message.type === 'hello') {
          if (!ready) { ready = true; this.active = true; this.delay = 1000; clearTimeout(timeout); resolve() }
          return
        }
        if (message.type === 'disconnect') { socket.close(); return }
        if (typeof message.envelope_id !== 'string') return
        const envelope = { type: message.type, body: message.payload, ack: async () => {
          if (socket.readyState !== WebSocket.OPEN) throw new Error('Slack socket closed before acknowledgement')
          socket.send(JSON.stringify({ envelope_id: message.envelope_id }))
        } }
        Promise.resolve(this.onEnvelope(envelope)).catch(this.onError)
      }
      socket.onerror = () => {
        this.onError()
        if (!ready) { clearTimeout(timeout); socket.close(); reject(new Error('Slack socket connection failed')) }
      }
      socket.onclose = () => {
        clearTimeout(timeout)
        clearInterval(heartbeat)
        clearTimeout(serverHeartbeat)
        if (this.ws === socket) this.active = false
        if (!ready) reject(new Error('Slack socket closed before hello'))
        if (!this.stopped && ready) this.scheduleReconnect()
      }
    })
  }
  scheduleReconnect() {
    if (this.stopped || this.timer) return
    this.timer = setTimeout(async () => {
      this.timer = undefined
      try { await this.connect() } catch { this.onError(); this.scheduleReconnect() }
    }, this.delay)
    this.delay = Math.min(this.delay * 2, 30_000)
  }
  async disconnect() {
    this.stopped = true
    this.active = false
    clearTimeout(this.timer)
    this.timer = undefined
    this.ws?.terminate()
  }
}

// conformance-only driver for the session feed scroll view. HID automation
// cannot target the feed pane (nested scrollables, no row test ids), so the
// conformance command transport drives it directly. drag/begin and drag/end
// run the feed's real gesture state machine (the same handlers a finger
// would hit); only the touch tracking itself is emulated, via animated
// scrollTo. deep links:
//   team-machine-conformance://conformance-command/scroll/feed/to/<y>/<0|1>
//   team-machine-conformance://conformance-command/scroll/feed/drag/begin
//   team-machine-conformance://conformance-command/scroll/feed/drag/end
//   team-machine-conformance://conformance-command/scroll/feed/momentum/end
export type ConformanceFeedDriver = {
  scrollTo: (y: number, animated: boolean) => void
  beginDrag: () => void
  endDrag: () => void
  endMomentum: () => void
}

export type ConformanceFeedScrollSample = {
  t: number
  y: number
  contentHeight: number
  viewport: number
  mounted: number
  total: number
  reserve: number
  drag: boolean
  mom: boolean
  rebuilt: boolean
}

const scrollSamples: ConformanceFeedScrollSample[] = []

// called from the feed's onScroll in conformance builds. device console is
// not routed anywhere readable, so the frame export carries these instead.
export function recordFeedScrollSample(sample: Omit<ConformanceFeedScrollSample, 't'>): void {
  debug.onScrollEvents++
  scrollSamples.push({ t: Date.now(), ...sample })
  if (scrollSamples.length > 4000) scrollSamples.splice(0, scrollSamples.length - 4000)
}

export function drainFeedScrollSamples(): ConformanceFeedScrollSample[] {
  return scrollSamples.splice(0, scrollSamples.length)
}

let driver: ConformanceFeedDriver | null = null

export type ConformanceFeedDriverDebug = {
  registered: boolean
  registerCalls: number
  unregisterCalls: number
  onScrollEvents: number
  commands: { t: number; kind: string; y?: number; animated?: boolean; drove: boolean }[]
  measured: { id: string; h: number; type: string }[]
}

const debug: ConformanceFeedDriverDebug = {
  registered: false,
  registerCalls: 0,
  unregisterCalls: 0,
  onScrollEvents: 0,
  commands: [],
  measured: [],
}

export function recordFeedRowMeasured(id: string, h: number, type: string): void {
  debug.measured.push({ id: id.slice(-12), h: Math.round(h), type })
  if (debug.measured.length > 60) debug.measured.splice(0, debug.measured.length - 60)
}

export function getFeedDriverDebug(): ConformanceFeedDriverDebug {
  return {
    registered: debug.registered,
    registerCalls: debug.registerCalls,
    unregisterCalls: debug.unregisterCalls,
    onScrollEvents: debug.onScrollEvents,
    commands: debug.commands.slice(),
    measured: debug.measured.slice(),
  }
}

export function registerConformanceFeedDriver(next: ConformanceFeedDriver | null): void {
  driver = next
  debug.registered = !!next
  if (next) debug.registerCalls++
  else debug.unregisterCalls++
}

// a hidden chat must not clear the driver a visible chat just registered.
export function releaseConformanceFeedDriver(expected: ConformanceFeedDriver): void {
  if (driver !== expected) return
  driver = null
  debug.registered = false
  debug.unregisterCalls++
}

export type ConformanceFeedCommand =
  | { kind: 'scroll-to'; y: number; animated: boolean }
  | { kind: 'drag-begin' }
  | { kind: 'drag-end' }
  | { kind: 'momentum-end' }

export function parseConformanceFeedCommand(command: string): ConformanceFeedCommand | undefined {
  if (command === 'scroll/feed/drag/begin') return { kind: 'drag-begin' }
  if (command === 'scroll/feed/drag/end') return { kind: 'drag-end' }
  if (command === 'scroll/feed/momentum/end') return { kind: 'momentum-end' }
  const prefix = 'scroll/feed/to/'
  if (!command.startsWith(prefix)) return undefined
  const rest = command.slice(prefix.length).split('/')
  if (rest.length !== 2) throw new Error(`invalid conformance feed command: ${command}`)
  const y = Number(rest[0])
  if (!Number.isFinite(y) || y < 0) {
    throw new Error(`invalid conformance feed command: ${command}`)
  }
  if (rest[1] !== '0' && rest[1] !== '1') {
    throw new Error(`invalid conformance feed command: ${command}`)
  }
  return { kind: 'scroll-to', y, animated: rest[1] === '1' }
}

export function runConformanceFeedCommand(command: ConformanceFeedCommand): boolean {
  const drove = !!driver
  debug.commands.push({
    t: Date.now(),
    kind: command.kind,
    ...(command.kind === 'scroll-to' ? { y: command.y, animated: command.animated } : {}),
    drove,
  })
  if (debug.commands.length > 100) debug.commands.splice(0, debug.commands.length - 100)
  if (!driver) return false
  switch (command.kind) {
    case 'scroll-to':
      driver.scrollTo(command.y, command.animated)
      return true
    case 'drag-begin':
      driver.beginDrag()
      return true
    case 'drag-end':
      driver.endDrag()
      return true
    case 'momentum-end':
      driver.endMomentum()
      return true
  }
}

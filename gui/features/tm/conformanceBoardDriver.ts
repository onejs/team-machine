export type ConformanceBoardScrollSample = {
  t: number
  y: number
  contentHeight: number
  viewport: number
  mounted: number
  total: number
}

const scrollSamples: ConformanceBoardScrollSample[] = []

// called from the overview board's onScroll in conformance builds. device
// console is not routed anywhere readable, so the frame export carries these.
export function recordBoardScrollSample(sample: Omit<ConformanceBoardScrollSample, 't'>): void {
  scrollSamples.push({ t: Date.now(), ...sample })
  if (scrollSamples.length > 4000) scrollSamples.splice(0, scrollSamples.length - 4000)
}

export function drainBoardScrollSamples(): ConformanceBoardScrollSample[] {
  return scrollSamples.splice(0, scrollSamples.length)
}

export type ConformanceBoardDriver = {
  scrollTo: (y: number, animated: boolean) => void
}

let driver: ConformanceBoardDriver | null = null

export function registerConformanceBoardDriver(next: ConformanceBoardDriver | null): void {
  driver = next
}

export type ConformanceBoardCommand = { kind: 'scroll-to'; y: number; animated: boolean }

// deep link: team-machine-conformance://conformance-command/scroll/board/to/<y>/<0|1>.
// y may be negative: the board rests at -clippedTop, and over-range targets
// clamp to the bounds, so a large negative y is a deterministic top reset.
export function parseConformanceBoardCommand(command: string): ConformanceBoardCommand | undefined {
  const prefix = 'scroll/board/to/'
  if (!command.startsWith(prefix)) return undefined
  const rest = command.slice(prefix.length).split('/')
  if (rest.length !== 2) throw new Error(`invalid conformance board command: ${command}`)
  const y = Number(rest[0])
  if (!Number.isFinite(y)) throw new Error(`invalid conformance board command: ${command}`)
  if (rest[1] !== '0' && rest[1] !== '1') {
    throw new Error(`invalid conformance board command: ${command}`)
  }
  return { kind: 'scroll-to', y, animated: rest[1] === '1' }
}

export function runConformanceBoardCommand(command: ConformanceBoardCommand): boolean {
  if (!driver) return false
  driver.scrollTo(command.y, command.animated)
  return true
}

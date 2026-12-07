const entriesStart = 144
const capacity = 32768
const headOffset = entriesStart + 8 * capacity

const lifecycle = 14
export const nativeScrollPhase = 22
export const scrollStep = 25

export async function readJournal(path: string) {
  const view = new DataView(await Bun.file(path).arrayBuffer())
  if (view.byteLength < headOffset + 8 || view.getBigUint64(0, true) !== 2n) {
    throw new Error('the diagnostics journal has an invalid header')
  }
  const pid = view.getInt32(32, true)
  const start = Number(view.getBigUint64(16, true))
  const head = Number(view.getBigUint64(headOffset, true))
  function* events() {
    for (let index = Math.max(0, head - capacity); index < head; index++) {
      const offset = entriesStart + 8 * (index % capacity)
      const data = view.getUint32(offset, true)
      yield {
        time: start + view.getUint32(offset + 4, true),
        kind: data >>> 24,
        value: data & 0xffffff,
      }
    }
  }
  function lastLifecycle() {
    // version 2 originally left these header bytes zero.
    const stored = view.getUint8(137)
    if (stored) return stored - 1
    let last: number | undefined
    for (const event of events()) if (event.kind === lifecycle) last = event.value
    return last
  }
  const lastEventAt = head ? start + view.getUint32(entriesStart + ((head - 1) % capacity) * 8 + 4, true) : start
  return { pid, start, lastEventAt, events, lastLifecycle }
}

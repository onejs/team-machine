// data-only terminal render products. term.ansi is the emulator-facing product;
// the native frame ring keeps its compact snapshot/bytes labels internally.

export type TerminalWireColor = number // 0xRRGGBB

export const TerminalCellAttrs = {
  bold: 1 << 0,
  dim: 1 << 1,
  italic: 1 << 2,
  underline: 1 << 3,
  doubleUnderline: 1 << 4,
  curlyUnderline: 1 << 5,
  dottedUnderline: 1 << 6,
  dashedUnderline: 1 << 7,
  blink: 1 << 8,
  inverse: 1 << 9,
  hidden: 1 << 10,
  strike: 1 << 11,
} as const

export type TerminalCursorShape = 'block' | 'underline' | 'bar'

export type TerminalCursor = {
  x: number
  y: number
  visible: boolean
  shape?: TerminalCursorShape
  color?: TerminalWireColor
}

export type TerminalCell = {
  text: string
  width: 0 | 1 | 2
  fg?: TerminalWireColor
  bg?: TerminalWireColor
  underline_color?: TerminalWireColor
  attrs: number
  hyperlink?: number
}

export type TerminalRowPatch = {
  y: number
  cells: TerminalCell[]
}

export type TerminalScrollbackMeta = {
  total_rows: number
  visible_start: number
  history_start_offset?: number
  history_end_offset?: number
}

export type TerminalPatch = {
  seq: number
  full: boolean
  cols: number
  rows: number
  cursor: TerminalCursor
  hyperlinks?: Record<number, string>
  changed_rows: TerminalRowPatch[]
  scrollback?: TerminalScrollbackMeta
}

export type TerminalPatchWsFrame = TerminalPatch & {
  type: 'term.patch'
  session_id: string
}

export type TerminalAnsiFrameKind = 'full' | 'delta'

export type TerminalAnsiFrame = {
  seq: number
  session_id: string
  kind: TerminalAnsiFrameKind
  cols: number
  rows: number
  bytes_b64: string
  baseline_seq?: number
  start_offset?: number
  end_offset?: number
}

export type TerminalAnsiWsFrame = TerminalAnsiFrame & {
  type: 'term.ansi'
}

// The wrapper-authoritative attach handshake (Superlogical ordering, see
// plans/ghostty-vt-authoritative-terminal.md). A client that embeds a real
// emulator asks for this instead of daemon-rendered `term.ansi`: it gets one
// O(screen) baseline, a ready boundary, then the exact PTY tee. The daemon
// never builds a terminal engine for such a client, so it costs no per-session
// renderer memory and no per-chunk render pass.
//
// Every payload below is just ANSI bytes destined for the client's emulator —
// `term.state` resets to its dimensions first, the rest are appended. That is
// why one decoder covers this handshake AND the legacy `term.ansi` product a
// pre-handshake daemon still answers with.

export type TerminalStateWsFrame = {
  type: 'term.state'
  seq: number
  session_id: string
  cols: number
  rows: number
  scrollback_rows: number
  pty_offset: number
  screen_b64: string
}

export type TerminalReadyWsFrame = {
  type: 'term.ready'
  seq: number
  session_id: string
}

export type TerminalOutputWsFrame = {
  type: 'term.output'
  seq: number
  session_id: string
  bytes_b64: string
}

/// An exact `pty.log` range. The legacy in-daemon adapter answers an
/// authoritative attach with these after its state/ready pair.
export type TerminalBytesWsFrame = {
  type: 'term.bytes'
  seq: number
  session_id: string
  bytes_b64: string
  start_offset: number
  end_offset: number
  reset?: boolean
}

/// One retained history chunk, newest first. Only sent when the attach asked
/// for history; the stage terminal does not, and ignores these.
export type TerminalScrollbackWsFrame = {
  type: 'term.scrollback'
  seq: number
  session_id: string
  start_row: number
  end_row: number
  bytes_b64: string
}

export type TerminalScrollbackEndWsFrame = {
  type: 'term.scrollback.end'
  seq: number
  session_id: string
}

/// The wrapper stream ended or lost framing. Recovery is to restart the cheap
/// handshake, never to patch up local state.
export type TerminalStreamEndWsFrame = {
  type: 'term.stream.end'
  seq: number
  session_id: string
  message: string
}

import assert from 'node:assert/strict'
import { base64ToBytes, bytesToBase64 } from '~/features/tm/api'
import {
  inspectScreenModes,
  resetThenScreen,
  resetThenScreenWithScrollback,
} from './useTerminalConnection'

// resetThenScreen must emit the RIS reset (ESC c = 0x1b 0x63) immediately followed
// by the screen bytes in one base64 payload so Ghostty clears and repaints in a
// single feed and never paints the blank reset state (the "empty → full" flash).
const RIS = [0x1b, 0x63]

function decode(b64: string): number[] {
  return Array.from(base64ToBytes(b64))
}

// a screen blob of arbitrary bytes (here: "hi" = 0x68 0x69)
const screenBytes = [0x68, 0x69]
const screenB64 = 'aGk=' // base64("hi")
assert.deepEqual(decode(screenB64), screenBytes, 'fixture sanity: base64("hi") decodes to [h,i]')

const out = decode(resetThenScreen(screenB64))
assert.deepEqual(
  out,
  [...RIS, ...screenBytes],
  'reset+screen must be RIS bytes immediately followed by the screen bytes, atomically',
)

// empty screen still carries the reset (used on a cleared-grid snapshot)
assert.deepEqual(decode(resetThenScreen('')), RIS, 'empty screen still emits the RIS reset')

const historyBytes = [0x6f, 0x6c, 0x64] // "old"
const historyB64 = 'b2xk'
assert.deepEqual(
  decode(resetThenScreen(screenB64, [historyB64])),
  [...RIS, ...historyBytes, ...screenBytes],
  'history is installed before the current screen in one atomic feed',
)

// the real wrapper screen blob is self-contained and already begins with RIS.
// emit exactly one reset before history so the screen's duplicate cannot erase it.
const risScreenB64 = 'G2NoaQ==' // base64(ESC c + "hi") - a self-contained blob
assert.deepEqual(
  decode(risScreenB64),
  [...RIS, ...screenBytes],
  'fixture sanity: blob starts with RIS',
)

const withRis = decode(resetThenScreen(risScreenB64, [historyB64]))
assert.deepEqual(
  withRis,
  [...RIS, ...historyBytes, ...screenBytes],
  'a self-contained screen blob keeps history ahead of its repaint',
)
assert.equal(
  withRis.filter((b, i) => b === 0x1b && withRis[i + 1] === 0x63).length,
  1,
  'exactly one RIS survives so the current screen cannot wipe scrollback',
)

const altEnter = [0x1b, 0x5b, 0x3f, 0x31, 0x30, 0x34, 0x39, 0x68]
const altScreenB64 = 'G1s/MTA0OWhjdXJyZW50'
assert.deepEqual(
  decode(resetThenScreen(altScreenB64, [historyB64])),
  [...RIS, ...altEnter, ...historyBytes, ...altEnter, ...Array.from(Buffer.from('current'))],
  'alternate-screen history enters the active screen before retained bytes replay',
)

assert.deepEqual(
  decode(resetThenScreen(screenB64, ['b2w=', 'ZA=='])),
  [...RIS, ...historyBytes, ...screenBytes],
  'independently encoded pages are joined as bytes before the current screen',
)

// history is not the bytes that drew the screen: its tail scrolls out of the
// viewport, one line feed per row, before the screen paints from home.
assert.deepEqual(
  decode(resetThenScreen(screenB64, [historyB64], 3)),
  [...RIS, ...historyBytes, 0x1b, 0x5b, 0x6d, 0x0a, 0x0a, 0x0a, 0x1b, 0x5b, 0x48, ...screenBytes],
  'the history tail leaves the viewport before the current screen paints',
)
assert.deepEqual(
  decode(resetThenScreen(screenB64, [], 3)),
  [...RIS, ...screenBytes],
  'a screen without history paints straight after the reset',
)

// --- inspectScreenModes ---
// Codex enters 1049h and enables SGR mouse tracking (1000/1002/1003/1006).
const codexModes = inspectScreenModes(
  Buffer.from('\x1bc\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1049h\x1b[Hcodex'),
)
assert.deepEqual(
  codexModes,
  { alternateScreen: true, mouseReporting: true },
  'codex rehydrate blob reports active alternate screen and mouse reporting',
)

// Agy primary rehydrate briefly restores inactive alt screen with ?47h...?47l
// before ending on primary screen.
const agyPrimaryModes = inspectScreenModes(
  Buffer.from('\x1bc\x1b[?47h\x1b[Halt\x1b[?47l\x1b[?2004h\x1b[Hprimary'),
)
assert.deepEqual(
  agyPrimaryModes,
  { alternateScreen: false, mouseReporting: false },
  'primary rehydrate that restores inactive alt screen ends on primary screen',
)

// Alt-screen TUI without mouse reporting (e.g. less/vim), even with SGR format 1006h left set.
const altNoMouseModes = inspectScreenModes(
  Buffer.from('\x1bc\x1b[?1049h\x1b[?1006h\x1b[Hless'),
)
assert.deepEqual(
  altNoMouseModes,
  { alternateScreen: true, mouseReporting: false },
  'alt-screen without mouse tracking distinguishes itself from Codex even if 1006h is set',
)

// Ghostty uses scalar mouse_event transitions (stream_terminal.zig:513-540):
// resetting any mouse event mode (1003l) disables mouse tracking even if 1000h ran earlier.
const scalarMouseReset = inspectScreenModes(
  Buffer.from('\x1bc\x1b[?1049h\x1b[?1000h\x1b[?1003h\x1b[?1003l'),
)
assert.deepEqual(
  scalarMouseReset,
  { alternateScreen: true, mouseReporting: false },
  '1000h, 1003h, 1003l disables mouse tracking just like Ghostty',
)

// X10 mode 9 only reports button presses, never wheel events.
const x10OnlyModes = inspectScreenModes(
  Buffer.from('\x1bc\x1b[?1049h\x1b[?9h'),
)
assert.deepEqual(
  x10OnlyModes,
  { alternateScreen: true, mouseReporting: false },
  'x10 mode 9 alone does not claim wheel-capable mouse reporting',
)

// --- resetThenScreenWithScrollback ---
// Wrapper chunks arrive newest-to-oldest; resetThenScreenWithScrollback sorts
// by startRow, strips the final trailing CRLF, and pushes exact rows without a
// blank separator row above the live screen.
const chunkOld = bytesToBase64(Buffer.from('row-1\r\nrow-2\r\n'))
const chunkNew = bytesToBase64(Buffer.from('row-3\r\n'))
const withSbSmall = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [
        { startRow: 2, endRow: 3, bytesB64: chunkNew },
        { startRow: 0, endRow: 2, bytesB64: chunkOld },
      ],
      5,
    ),
  ),
).toString('latin1')
assert.equal(
  withSbSmall,
  '\x1bcrow-1\r\nrow-2\r\nrow-3\x1b[m\x1b[5;1H\n\n\n\x1b[2J\x1b[Hhi',
  'scrollback shorter than viewport pushes only its exact row count with no blank gap',
)

// Narrow viewport wrapping: ANSI SGR escapes do not add width, while a 12-char
// line reflowed from 20 cols to a 10-col viewport wraps to 2 physical rows (2 + 1 = 3).
const wrappedChunk = bytesToBase64(Buffer.from('\x1b[36m123456789012\x1b[0m\r\nshort\r\n'))
const withSbWrapped = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 2, bytesB64: wrappedChunk }],
      8,
      20,
      10,
    ),
  ),
).toString('latin1')
assert.equal(
  withSbWrapped,
  '\x1bc\x1b[36m123456789012\x1b[0m\r\nshort\x1b[m\x1b[8;1H\n\n\n\x1b[2J\x1b[Hhi',
  'wrapped ANSI scrollback pushes exact wrapped physical rows without blank seams',
)

// Ten decomposed e+acute graphemes occupy 10 cells (1 row) in a 10-column viewport.
const decomposedLine = 'e\u0301'.repeat(10)
const withSbDecomposed = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 1, bytesB64: bytesToBase64(Buffer.from(`${decomposedLine}\r\n`)) }],
      8,
      20,
      10,
    ),
  ),
).toString('utf8')
assert.equal(
  withSbDecomposed,
  `\x1bc${decomposedLine}\x1b[m\x1b[8;1H\n\x1b[2J\x1b[Hhi`,
  'combining graphemes count by terminal cell width and push 1 row in a 10-col viewport',
)

// Wide East Asian glyphs occupy 2 terminal cells each: 6 CJK chars = 12 cells = 2 rows in 10 cols.
const wideLine = '漢'.repeat(6)
const withSbWide = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 1, bytesB64: bytesToBase64(Buffer.from(`${wideLine}\r\n`)) }],
      8,
      20,
      10,
    ),
  ),
).toString('utf8')
assert.equal(
  withSbWide,
  `\x1bc${wideLine}\x1b[m\x1b[8;1H\n\n\x1b[2J\x1b[Hhi`,
  'wide east asian glyphs count as 2 terminal cells per grapheme when reflowing',
)

// Wide glyph hitting the final column inserts a padding cell and wraps early:
// abcd界wxyz in a 5-col viewport wraps across 3 Ghostty rows (abcd_, 界wxy, z).
const boundaryWide = 'abcd界wxyz'
const withSbBoundaryWide = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 1, bytesB64: bytesToBase64(Buffer.from(`${boundaryWide}\r\n`)) }],
      8,
      10,
      5,
    ),
  ),
).toString('utf8')
assert.equal(
  withSbBoundaryWide,
  `\x1bc${boundaryWide}\x1b[m\x1b[8;1H\n\n\n\x1b[2J\x1b[Hhi`,
  'wide glyph at the last column accounts for its padding cell and pushes 3 rows',
)

// Text-default pictographic symbols (©, ™) occupy 1 cell in Ghostty unless
// followed by U+FE0F: abcd©wxyz and abcd™wxyz in 5 cols occupy 2 rows, while
// default-emoji presentation (🚀) occupies 2 cells and pushes 3 rows.
for (const symbol of ['©', '™']) {
  const line = `abcd${symbol}wxyz`
  const out = Buffer.from(
    base64ToBytes(
      resetThenScreenWithScrollback(
        risScreenB64,
        [{ startRow: 0, endRow: 1, bytesB64: bytesToBase64(Buffer.from(`${line}\r\n`)) }],
        8,
        10,
        5,
      ),
    ),
  ).toString('utf8')
  assert.equal(
    out,
    `\x1bc${line}\x1b[m\x1b[8;1H\n\n\x1b[2J\x1b[Hhi`,
    `text-default symbol ${symbol} counts as 1 cell and pushes 2 rows in 5 cols`,
  )
}
const emojiBoundary = 'abcd🚀wxyz'
const withSbEmojiBoundary = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 1, bytesB64: bytesToBase64(Buffer.from(`${emojiBoundary}\r\n`)) }],
      8,
      10,
      5,
    ),
  ),
).toString('utf8')
assert.equal(
  withSbEmojiBoundary,
  `\x1bc${emojiBoundary}\x1b[m\x1b[8;1H\n\n\n\x1b[2J\x1b[Hhi`,
  'emoji-presentation glyph at the last column counts as 2 cells and pushes 3 rows',
)

// When baselineCols matches viewportCols, authoritative row counts are used directly.
const withSbMatchingCols = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 1, bytesB64: bytesToBase64(Buffer.from(`${decomposedLine}\r\n`)) }],
      8,
      10,
      10,
    ),
  ),
).toString('utf8')
assert.equal(
  withSbMatchingCols,
  `\x1bc${decomposedLine}\x1b[m\x1b[8;1H\n\x1b[2J\x1b[Hhi`,
  'matching geometry trusts authoritative row count without extra reflow padding',
)

// Defense-in-depth trim: if a pre-deploy two-socket daemon delivers trailing rows
// beyond baselineScrollbackRows, rows past the snapshot cutoff are dropped cleanly.
const withSbTrimmed = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 2, bytesB64: bytesToBase64(Buffer.from('X\r\nA\r\n')) }],
      5,
      10,
      10,
      1,
    ),
  ),
).toString('latin1')
assert.equal(
  withSbTrimmed,
  '\x1bcX\x1b[m\x1b[5;1H\n\x1b[2J\x1b[Hhi',
  'scrollback rows beyond baselineScrollbackRows are trimmed before splicing',
)

const withSbLarge = Buffer.from(
  base64ToBytes(
    resetThenScreenWithScrollback(
      risScreenB64,
      [{ startRow: 0, endRow: 10, bytesB64: bytesToBase64(Buffer.from('a\r\nb\r\n')) }],
      4,
    ),
  ),
).toString('latin1')
assert.equal(
  withSbLarge,
  '\x1bc' + 'a\r\nb\x1b[m\x1b[4;1H\n\n\n\n\x1b[2J\x1b[Hhi',
  'scrollback deeper than viewport pushes one full viewport cleanly into scrollback',
)

console.log('terminalReset.test passed')

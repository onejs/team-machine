import { DESKTOP_SIDEBAR_WIDTH, resolveDesktopSidebarWidth } from './sidebarState'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

assert(
  resolveDesktopSidebarWidth(400, false) === DESKTOP_SIDEBAR_WIDTH,
  'macOS uses the shared default width spec and lets PeachMacSplit synchronize live width',
)
assert(
  resolveDesktopSidebarWidth(400, true).ideal === 400,
  'web/linux preserves a stored sidebar width across sections',
)
assert(
  resolveDesktopSidebarWidth(120, true).ideal === DESKTOP_SIDEBAR_WIDTH.min,
  'stored width below minimum clamps to min',
)
assert(
  resolveDesktopSidebarWidth(900, true).ideal === DESKTOP_SIDEBAR_WIDTH.max,
  'stored width above maximum clamps to max',
)
assert(
  resolveDesktopSidebarWidth(null, true) === DESKTOP_SIDEBAR_WIDTH,
  'null stored width falls back to shared default spec',
)

console.log('sidebarState.test.ts PASS')

import {
  type Corner,
  FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE,
  PIP_BAND_ROW_HEIGHT,
  HIDDEN_LEFT,
  HIDDEN_NONE,
  HIDDEN_RIGHT,
  type Insets,
  type Screen,
  type TerminalFrameInput,
  cornerCenter,
  cornerOrigin,
  expandedFrame,
  focusedPaneContentHeight,
  hiddenOrigin,
  hiddenSideForDockedSideRelease,
  hiddenSlotOrigin,
  nearestCorner,
  projectPoint,
  shouldRevealHiddenSide,
  sideSlotYPositions,
  terminalFocusedFrame,
  tuckedCornerForY,
} from './floatingCardGeometry'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`FLOATCARD_FAIL ${message}`)
    process.exit(1)
  }
}

// iPhone-ish portrait geometry with a notch + home indicator.
const screen: Screen = { w: 390, h: 844 }
const insets: Insets = { top: 59, bottom: 34, left: 0, right: 0 }
const miniW = 150
const miniH = 200
const margin = 16

// --- expandedFrame: full screen minus insets + even margin ---
const ef = expandedFrame(screen, insets, margin)
assert(ef.x === 16 && ef.y === 75, 'expanded frame top-left clears inset + margin')
assert(ef.w === 358, 'expanded frame width = screen - 2*margin')
assert(ef.h === 844 - 59 - 34 - 32, 'expanded frame height = screen - insets - 2*margin')

// --- cornerOrigin: each corner sits inside its inset + margin ---
const tl = cornerOrigin('tl', screen, insets, miniW, miniH, margin)
assert(tl.x === 16 && tl.y === 75, 'tl origin = (left+margin, top+margin)')
const br = cornerOrigin('br', screen, insets, miniW, miniH, margin)
assert(br.x === 390 - 16 - 150, 'br origin x = screen - margin - miniW')
assert(br.y === 844 - 34 - 16 - 200, 'br origin y = screen - bottomInset - margin - miniH')
const tr = cornerOrigin('tr', screen, insets, miniW, miniH, margin)
assert(tr.x === 390 - 16 - 150 && tr.y === 75, 'tr origin = (right, top)')
const bl = cornerOrigin('bl', screen, insets, miniW, miniH, margin)
assert(bl.x === 16 && bl.y === 844 - 34 - 16 - 200, 'bl origin = (left, bottom)')
const ml = cornerOrigin('ml', screen, insets, miniW, miniH, margin)
assert(ml.x === 16 && ml.y === Math.round((tl.y + bl.y) / 2), 'ml origin = (left, middle)')
const mr = cornerOrigin('mr', screen, insets, miniW, miniH, margin)
assert(mr.x === tr.x && mr.y === Math.round((tr.y + br.y) / 2), 'mr origin = (right, middle)')

// docked cards stay fully on-screen within the safe area.
for (const c of ['tl', 'ml', 'bl', 'tr', 'mr', 'br'] as Corner[]) {
  const o = cornerOrigin(c, screen, insets, miniW, miniH, margin)
  assert(o.x >= insets.left, `${c} not off left edge`)
  assert(o.x + miniW <= screen.w - insets.right, `${c} not off right edge`)
  assert(o.y >= insets.top, `${c} not under notch`)
  assert(o.y + miniH <= screen.h - insets.bottom, `${c} not under home indicator`)
}

// --- nearestCorner: a point planted near each side section snaps to that section ---
assert(nearestCorner({ x: 10, y: 10 }, screen, insets, miniW, miniH, margin) === 'tl', 'top-left → tl')
assert(nearestCorner({ x: 10, y: 422 }, screen, insets, miniW, miniH, margin) === 'ml', 'mid-left → ml')
assert(nearestCorner({ x: 380, y: 10 }, screen, insets, miniW, miniH, margin) === 'tr', 'top-right → tr')
assert(nearestCorner({ x: 380, y: 422 }, screen, insets, miniW, miniH, margin) === 'mr', 'mid-right → mr')
assert(nearestCorner({ x: 10, y: 830 }, screen, insets, miniW, miniH, margin) === 'bl', 'bottom-left → bl')
assert(nearestCorner({ x: 380, y: 830 }, screen, insets, miniW, miniH, margin) === 'br', 'bottom-right → br')

// dead-center is equidistant from ml and mr; resolves deterministically via CORNERS order.
const mid = nearestCorner({ x: 195, y: 422 }, screen, insets, miniW, miniH, margin)
assert(['tl', 'ml', 'bl', 'tr', 'mr', 'br'].includes(mid), 'center resolves to some side zone')

// a point equidistant between ml and mr resolves to ml (CORNERS order).
const c0 = cornerCenter('ml', screen, insets, miniW, miniH, margin)
const c3 = cornerCenter('mr', screen, insets, miniW, miniH, margin)
const exactMid = { x: (c0.x + c3.x) / 2, y: (c0.y + c3.y) / 2 }
assert(nearestCorner(exactMid, screen, insets, miniW, miniH, margin) === 'ml', 'symmetric middle tie → ml (CORNERS order)')

// --- projectPoint + nearestCorner: a slow drag near top-left that is FLUNG hard
// toward bottom-right should dock bottom-right, not top-left (velocity wins) ---
const release = { x: 60, y: 120 } // near top-left
const slow = projectPoint(release, { x: 50, y: 50 }, 0.12) // barely moving → still tl
assert(nearestCorner(slow, screen, insets, miniW, miniH, margin) === 'tl', 'slow release stays tl')
const flung = projectPoint(release, { x: 3000, y: 6000 }, 0.12) // hard throw down-right
assert(
  nearestCorner(flung, screen, insets, miniW, miniH, margin) === 'br',
  'hard fling toward bottom-right docks br despite starting top-left'
)

// --- hidden edge positions: a tucked card leaves only a small grab sliver visible
// and still clamps vertically to the safe-area rail. ---
const peek = 18
const hiddenLeft = hiddenOrigin(HIDDEN_LEFT, screen, insets, miniW, miniH, margin, peek, 900)
assert(hiddenLeft.x === -miniW + peek, 'left hidden origin leaves only peek visible')
assert(hiddenLeft.y === br.y, 'left hidden origin clamps below the home indicator')
const hiddenRight = hiddenOrigin(HIDDEN_RIGHT, screen, insets, miniW, miniH, margin, peek, -200)
assert(hiddenRight.x === screen.w - peek, 'right hidden origin leaves only peek visible')
assert(hiddenRight.y === tl.y, 'right hidden origin clamps below the notch')

// --- release classification: ordinary corner throws still dock, while releases
// physically or projectively past the side rails hide offscreen. ---
const overshoot = 32
assert(
  hiddenSideForDockedSideRelease(
    'tl',
    tl,
    cornerCenter('tl', screen, insets, miniW, miniH, margin),
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_NONE,
  'docked top-left is not hidden'
)
assert(
  hiddenSideForDockedSideRelease(
    'tl',
    { x: -40, y: tl.y },
    { x: 60, y: tl.y },
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_LEFT,
  'dragging the card past the left edge hides left'
)
assert(
  hiddenSideForDockedSideRelease(
    'br',
    { x: -40, y: tl.y },
    { x: 60, y: tl.y },
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_NONE,
  'left-edge overshoot from a right-side start docks first'
)
assert(
  hiddenSideForDockedSideRelease(
    'tr',
    tr,
    { x: screen.w + overshoot + 1, y: tr.y + miniH / 2 },
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_RIGHT,
  'fling projected past the right edge hides right'
)

assert(
  hiddenSideForDockedSideRelease(
    'br',
    { x: screen.w + overshoot + 1 - miniW, y: br.y },
    { x: screen.w + overshoot + 1, y: br.y + miniH / 2 },
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_RIGHT,
  'outward push from bottom-right hides right'
)
assert(
  hiddenSideForDockedSideRelease(
    'br',
    { x: screen.w + overshoot + 1 - miniW, y: tr.y },
    { x: screen.w + overshoot + 1, y: tr.y + miniH / 2 },
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_RIGHT,
  'diagonal outward fling from bottom-right still hides right'
)
assert(
  hiddenSideForDockedSideRelease(
    'br',
    { x: tr.x, y: tr.y },
    { x: tr.x + miniW / 2, y: tr.y + miniH / 2 },
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_NONE,
  'diagonal corner change without side-rail overshoot still docks'
)
assert(
  hiddenSideForDockedSideRelease(
    'br',
    { x: insets.left - overshoot - 1, y: br.y },
    { x: insets.left - overshoot - 1, y: br.y + miniH / 2 },
    screen,
    insets,
    miniW,
    overshoot
  ) === HIDDEN_NONE,
  'dragging from right side across the left rail docks first'
)

// --- reveal: the visible edge tab requires an inward pull or inward velocity. ---
assert(shouldRevealHiddenSide(HIDDEN_LEFT, 46, 0, 44, 650), 'left hidden tab reveals on inward drag')
assert(shouldRevealHiddenSide(HIDDEN_RIGHT, -46, 0, 44, 650), 'right hidden tab reveals on inward drag')
assert(!shouldRevealHiddenSide(HIDDEN_LEFT, 12, -900, 44, 650), 'left hidden tab stays hidden on outward fling')
assert(shouldRevealHiddenSide(HIDDEN_RIGHT, -4, -900, 44, 650), 'right hidden tab reveals on inward fling')

// --- focused terminal frame geometry ---
// These lock the invariants that removing the bottom clearance broke ("terminal way
// off screen on open"). The frame is an EXPLICIT height (Ghostty re-grids once), so it
// must always sit strictly inside the keyboard-avoiding pane; the clearance is the slack
// that keeps it there across the on-thread/off-thread keyboard-inset split.
const termBase = (keyboardInset: number, bottomClearance = FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE): TerminalFrameInput => ({
  screenHeight: 844,
  insetTop: 59,
  insetBottom: 34,
  accessoryInset: 42,
  keyboardGap: 8,
  keyboardInset,
  bottomClearance,
  minHeight: 44,
})

// #9: the clearance is now a small TOKEN, not divergence slack. FloatingSessionCard drives
// the pane and the frame from one settled keyboard inset, so they no longer diverge. The
// clearance is now the shared PiP bottom control band strip: the band's close/minimize
// controls render INSIDE this reserved strip, so the last terminal row never sits under
// chrome (the invariant that killed the old floating overlay button). Pin it to the band
// row height so the strip can neither collapse (controls over terminal rows) nor grow
// past the band (the old fat 60px wasted-space band).
assert(FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE === PIP_BAND_ROW_HEIGHT, 'terminal bottom clearance reserves exactly the shared control band row')

// keyboard hidden: the corner-PiP preview height and the focused height are IDENTICAL,
// so expanding the docked PiP is a pure visual morph with no PTY cols/rows re-grid.
const hidden = terminalFocusedFrame(termBase(0))
assert(hidden.restingHeight === hidden.focusedHeight, 'keyboard-hidden resting height === focused height (no re-grid on expand)')

// the focused frame fits inside the pane by exactly the (token) clearance across keyboard
// states — the "wasted band" below the terminal is now only that token, and the frame
// never overflows the pane's overflow:hidden clip.
for (const kb of [0, 42, 150, 300]) {
  const frame = terminalFocusedFrame(termBase(kb))
  const pane = focusedPaneContentHeight(termBase(kb))
  assert(frame.focusedHeight <= pane, `focused frame (kb=${kb}) fits within the pane`)
  assert(pane - frame.focusedHeight === FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE, `focused frame (kb=${kb}) sits exactly clearance below the pane bottom`)
  assert(frame.focusedHeight + 59 <= 844, `focused frame (kb=${kb}) top+height stays on screen`)
}

// a real software keyboard shrinks the focused frame (keyboard avoidance) below the
// keyboard-hidden height, and it never collapses below the minimized floor.
const kbUp = terminalFocusedFrame(termBase(300))
assert(kbUp.focusedHeight < hidden.focusedHeight, 'a software keyboard shrinks the focused frame')
assert(kbUp.focusedHeight >= 44, 'focused frame never collapses below the minimized floor')

// an absurd keyboard taller than the screen floors at minHeight instead of going negative.
const kbHuge = terminalFocusedFrame(termBase(1000))
assert(kbHuge.focusedHeight === 44, 'an over-tall keyboard floors the focused frame at minHeight')

// with the divergence fixed at the source, a zero clearance sits the frame dead-flush with
// the pane (safe now — no off-screen — because the pane and frame resolve identically); we
// keep the small token above only so the float minimize button reads as lifted, not butted.
const flush = terminalFocusedFrame(termBase(0, 0))
assert(focusedPaneContentHeight(termBase(0, 0)) - flush.focusedHeight === 0, 'zero clearance sits the frame flush with the pane')

// --- side slots: multiple tucked decks avoid overlapping when room exists ---
const slotScreen: Screen = { w: 402, h: 874 }
const slotInsets: Insets = { top: 111, bottom: 134, left: 0, right: 0 }
const slotMiniW = 132
const slotMiniH = 158
const slotMargin = 14
const rightSlots = sideSlotYPositions(HIDDEN_RIGHT, slotScreen, slotInsets, slotMiniH, slotMargin)
assert(rightSlots.length === 3, 'portrait phone fits 3 vertical side slots')
assert(rightSlots[1] - rightSlots[0] >= slotMiniH + 12, 'top and middle slots have >= gap clearance')
assert(rightSlots[2] - rightSlots[1] >= slotMiniH + 12, 'middle and bottom slots have >= gap clearance')

// dropping onto an empty edge keeps natural clamped Y
const firstTop = hiddenSlotOrigin(HIDDEN_RIGHT, slotScreen, slotInsets, slotMiniW, slotMiniH, slotMargin, peek, rightSlots[0] + 10, [])
assert(firstTop.x === slotScreen.w - peek && firstTop.y === rightSlots[0] + 10, 'unobstructed tucked deck stays at clamped release Y')

// pulling a second deck onto the occupied top slot packs snugly right below it with SIDE_SLOT_GAP clearance
const secondBelow = hiddenSlotOrigin(HIDDEN_RIGHT, slotScreen, slotInsets, slotMiniW, slotMiniH, slotMargin, peek, rightSlots[0] + 5, [rightSlots[0]])
assert(secondBelow.y === rightSlots[0] + slotMiniH + 12, 'pulling onto occupied top slot packs closely below with 12pt gap')

// pulling onto an occupied bottom slot packs snugly directly above it
const secondAbove = hiddenSlotOrigin(HIDDEN_RIGHT, slotScreen, slotInsets, slotMiniW, slotMiniH, slotMargin, peek, rightSlots[2], [rightSlots[2]])
assert(secondAbove.y === rightSlots[2] - (slotMiniH + 12), 'pulling onto occupied bottom slot packs closely above with 12pt gap')

// pulling onto the top slot when top and bottom are occupied fits snugly below top without hitting bottom
const thirdMiddle = hiddenSlotOrigin(HIDDEN_RIGHT, slotScreen, slotInsets, slotMiniW, slotMiniH, slotMargin, peek, rightSlots[0], [rightSlots[0], rightSlots[2]])
assert(thirdMiddle.y === rightSlots[0] + slotMiniH + 12, 'third tucked deck fits cleanly between top and bottom')

// bottom slot maps to bottom corner (composer lift); middle slot maps to middle section; top slot maps to top corner
assert(tuckedCornerForY(HIDDEN_RIGHT, rightSlots[0], slotScreen, slotInsets, slotMiniH, slotMargin) === 'tr', 'top right slot keeps tr')
assert(tuckedCornerForY(HIDDEN_RIGHT, rightSlots[1], slotScreen, slotInsets, slotMiniH, slotMargin) === 'mr', 'middle right slot maps to mr')
assert(tuckedCornerForY(HIDDEN_LEFT, rightSlots[1], slotScreen, slotInsets, slotMiniH, slotMargin) === 'ml', 'middle left slot maps to ml')
assert(tuckedCornerForY(HIDDEN_RIGHT, rightSlots[2], slotScreen, slotInsets, slotMiniH, slotMargin) === 'br', 'bottom right slot maps to br')
assert(tuckedCornerForY(HIDDEN_LEFT, rightSlots[2], slotScreen, slotInsets, slotMiniH, slotMargin) === 'bl', 'bottom left slot maps to bl')

// tight screen with keyboard up (only 2 slots fit)
const kbSlotInsets: Insets = { top: 111, bottom: 350, left: 0, right: 0 }
const kbSlots = sideSlotYPositions(HIDDEN_RIGHT, slotScreen, kbSlotInsets, slotMiniH, slotMargin)
assert(kbSlots.length === 2, 'keyboard-up phone still fits 2 non-overlapping side slots')
assert(
  hiddenSlotOrigin(HIDDEN_RIGHT, slotScreen, kbSlotInsets, slotMiniW, slotMiniH, slotMargin, peek, kbSlots[0], [kbSlots[0]]).y === kbSlots[0] + slotMiniH + 12,
  'keyboard-up second deck packs closely below first slot above keyboard'
)

console.log(`FLOATCARD_PASS cases=${cases}`)

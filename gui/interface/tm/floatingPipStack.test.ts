import {
  DECK_COMPOSER_CARD_INSET,
  DECK_COMPOSER_SIDE_INSET,
  EXP_MARGIN,
  MINI_H,
  MINI_MARGIN,
  OFF_DECK_STEP,
  collectOccupiedSlotYs,
  computeTuckedSlotTarget,
  placeFeedCards,
  rowStepForIndex,
  rowStepForKey,
  sharedItemReply,
  sharedItemSubject,
  stackOffsetForStep,
  type FloatingPipPeerPosition,
} from './floatingPipStack'
import { HIDDEN_LEFT, HIDDEN_NONE, HIDDEN_RIGHT, SIDE_SLOT_GAP } from './floatingCardGeometry'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`PIPSTACK_FAIL ${message}`)
    process.exit(1)
  }
}

const openCard = { id: 'open', key: 2 }
const question = { id: 'question', key: 3 }
const share = { id: 'share', key: 4 }
const update = { id: 'update', key: 5 }
const deck = { items: [{ id: 'queued', key: 1 }, openCard], frontIndex: 1 }
const burst = placeFeedCards(deck, [question, share, { id: 'open', key: 6 }], true)
const requeued = placeFeedCards(burst, [{ id: 'queued', key: 7 }, update], true)
assert(burst.items[burst.frontIndex] === openCard &&
  burst.items[burst.frontIndex + 1] === question &&
  burst.items[burst.frontIndex + 2] === share, 'a burst queues in order behind the same mounted card, even on a re-deal')
assert(requeued.items[requeued.frontIndex] === openCard &&
  requeued.items.map((card) => card.id).join() === 'open,queued,update,question,share', 'a later batch requeues a card once and adjusts the index without changing the front')
assert(placeFeedCards({ items: [], frontIndex: 0 }, [question, share], true).items[0] === question &&
  placeFeedCards(deck, [share], false).items[0] === share, 'an empty deck or an explicit presentation opens the first dealt card')

// --- rowStepForIndex: the deck is a row, and a step is a position in it ---
// Paging never re-orders the deck; it changes which index is presented. So the
// only thing a card needs is its signed step from the presented one, wrapped the
// short way round so paging past either end continues into the other.
assert(rowStepForIndex(0, 0, 3) === 0, 'the presented card steps 0 from itself')
assert(rowStepForIndex(1, 0, 3) === 1, 'the next card comes in from the right')
assert(rowStepForIndex(2, 0, 3) === -1, 'the card behind the front is reached from the left')

// wrapping is what makes a row a deck rather than a list: the far end of the
// order is one step away, not count-1 steps away.
assert(rowStepForIndex(2, 1, 3) === 1, 'the last card is one step past the middle one')
assert(rowStepForIndex(0, 2, 3) === 1, 'the first card is one step past the last one')
assert(rowStepForIndex(1, 2, 3) === -1, 'and one step the other way reaches the middle one')

// a two-card deck alternates: there is no "behind", only the other card, and it
// sits exactly half the deck away whichever one is presented, so it is the tie
// below and resolves forward BOTH ways. That is what keeps a pile a pile: the
// stack draws step 1 only, and a two-card deck that reported -1 from one side
// had no card behind the presented one on every other page.
assert(rowStepForIndex(1, 0, 2) === 1, 'a two-card deck pages forward to the other card')
assert(rowStepForIndex(0, 1, 2) === 1, 'and the other card is still the one behind from that side')

// a step is measured from the ROUNDED index: frontIndex is animated, and a card
// that is still sliding in must already report the step it is arriving at rather
// than a fractional one, or the row would resize under the animation.
assert(rowStepForIndex(1, 0.4, 3) === 1, 'a front sliding toward 0 still ranks the next card at 1')
assert(rowStepForIndex(2, 0.4, 3) === -1, 'and still reaches the card behind it from the left')
// the wrap flips at the midpoint, together, for both neighbours: from 0.5 on the
// presented card IS index 1, so index 2 has become the one coming in from the right.
assert(rowStepForIndex(2, 0.6, 3) === 1, 'past the midpoint the card ahead is forward')
assert(rowStepForIndex(0, 0.6, 3) === -1, 'and the card just left is now behind')

// a one-card deck has nothing to page to, and an empty deck has no positions at
// all. Both must be inert rather than dividing by a count that is not there.
assert(rowStepForIndex(0, 0, 1) === 0, 'a one-card deck keeps its only card at step 0')
assert(rowStepForIndex(0, 0, 0) === 0, 'an empty deck has no step')
assert(rowStepForIndex(3, 1, 0) === 0, 'an empty deck has no step for any index')

// the exact tie — a card halfway round an even deck — resolves forward, so it is
// always reached by paging on rather than by a direction that depends on rounding.
assert(rowStepForIndex(2, 0, 4) === 2, 'the card opposite an even deck is two steps forward')

// --- stackOffsetForStep: the flat stack the deck sits behind ---
// The stack behind the presented card does not depend on HOW deep a card is, only
// on whether it is behind at all. That is what lets a page animate one card: when
// the presented index moves, the cards behind keep the exact same offset, so there
// is nothing to spring. The old per-rank fan sprang every card in the deck.
const front = stackOffsetForStep(0)
assert(front.x === 0 && front.y === 0, 'the presented card carries no stack offset')
const back = stackOffsetForStep(1)
assert(back.x < 0, 'a right-docked deck steps the card behind LEFT so its edge shows')
assert(back.y > 0, 'and down, so the stack reads as a pile rather than one card')
assert(back.opacity === 1, 'the first card behind is drawn')

// the stack grows inward from the screen edge.
for (const [corner, dx, dy] of [
  ['tl', 1, 1],
  ['tr', -1, 1],
  ['bl', 1, -1],
  ['br', -1, -1],
] as const) {
  const offset = stackOffsetForStep(1, 0, corner)
  assert(Math.sign(offset.x) === dx, `a ${corner} deck piles ${dx > 0 ? 'right' : 'left'}`)
  assert(Math.sign(offset.y) === dy, `a ${corner} deck piles ${dy > 0 ? 'down' : 'up'}`)
}

// the whole point: every deeper card sits in exactly the same place as the first
// one behind. nothing behind the presented card moves when the deck pages.
for (const depth of [2, 3, 7, 40]) {
  const deeper = stackOffsetForStep(depth)
  assert(deeper.x === back.x && deeper.y === back.y, `rank ${depth} sits where rank 1 sits`)
  assert(deeper.opacity === 0, `rank ${depth} is not drawn`)
}

// a card ahead in the wrapping row has no place in the stack, and a negative step
// must not push it off in the other direction.
assert(stackOffsetForStep(-1).x === 0, 'a card ahead of the presented one carries no offset')
assert(stackOffsetForStep(-1).opacity === 0, 'and is not drawn behind the presented card')

// a deck tucked off the screen edge flattens toward its base position, animated
// (the collapse is a shared value), so the sliver reads as one object.
const docked = stackOffsetForStep(1, 0)
const tucked = stackOffsetForStep(1, 1)
assert(tucked.x === 0 && tucked.y === 0, 'a fully tucked deck has no stack spread left')
const halfTucked = stackOffsetForStep(1, 0.5)
assert(
  Math.abs(halfTucked.x) < Math.abs(docked.x) && Math.abs(halfTucked.x) > Math.abs(tucked.x),
  'the collapse interpolates so the flatten rides out with the tuck'
)
assert(stackOffsetForStep(1, 4).x === 0, 'a collapse past 1 clamps rather than inverting')

// --- a reply on a shared card names the item it is about ---
// the agent that shared several items gets the id and title with every reply,
// so it edits the item the user was looking at.
const subject = sharedItemSubject('Release notes', 'sh-41')
assert(
  sharedItemReply(subject, 'make the second section shorter') ===
    'About the shared item “Release notes” (share sh-41): make the second section shorter',
  'a dictated reply leads with the share title and id'
)
assert(sharedItemReply(undefined, 'hello') === 'hello', 'a card that names no shared item sends the words as spoken')

// a close reindexes the next card when the new order commits.
assert(rowStepForKey(12, [10, 11, 12], 1) === 1, 'the incoming card stays behind during a close')
assert(rowStepForKey(12, [10, 12], 1) === 0, 'the incoming card is presented after the commit')
assert(rowStepForKey(11, [10, 12], 1) === OFF_DECK_STEP, 'the dropped card is past every drawn step')

// --- the reply composer sits evenly inside the expanded card ---
// the composer keeps the same gap from the card's bottom edge as from its
// left and right inner edges (sideInset is measured from the screen edge,
// which already includes EXP_MARGIN).
assert(
  DECK_COMPOSER_CARD_INSET === DECK_COMPOSER_SIDE_INSET - EXP_MARGIN,
  `the composer sits ${DECK_COMPOSER_CARD_INSET}pt off the card bottom but ${DECK_COMPOSER_SIDE_INSET - EXP_MARGIN}pt off the card sides`
)

assert(sharedItemReply(subject, 'change this cut', 83.9) === `About the ${subject}: At 1:23 in the video: change this cut`, 'video reply labels complete playback seconds inside the share context')
assert(sharedItemReply(undefined, 'start', 0) === 'At 0:00 in the video: start', 'video reply at the beginning labels zero')
assert(sharedItemReply(undefined, 'hour', 3661.8) === 'At 1:01:01 in the video: hour', 'video reply labels hours')
assert(sharedItemReply(undefined, 'before hour', 3599.9) === 'At 59:59 in the video: before hour', 'video reply does not wrap minutes before an hour')
assert(!sharedItemReply(subject, 'bare clock', 12).startsWith('['), 'video reply carries no bare bracket clock')
for (const invalid of [undefined, NaN, Infinity, -1]) {
  assert(sharedItemReply(subject, 'image reply', invalid) === `About the ${subject}: image reply`, 'non-video or unavailable playback preserves reply text')
}

// --- collectOccupiedSlotYs & computeTuckedSlotTarget: side-edge slot allocation ---
const sv = <T,>(value: T) => ({ get: () => value })
const peer = (opts: {
  active?: number
  hydrated?: number
  side?: -1 | 0 | 1
  corner?: 'tl' | 'tr' | 'bl' | 'br'
  storedY?: number
}): FloatingPipPeerPosition => ({
  active: sv(opts.active ?? 1),
  isHydrated: sv(opts.hydrated ?? 1),
  hiddenSide: sv(opts.side ?? HIDDEN_NONE),
  dockedCorner: sv(opts.corner ?? 'tr'),
  tuckedTargetStoredY: sv(opts.storedY ?? 136),
})

const testScreen = { w: 402, h: 874 }
const testInsets = { top: 120, bottom: 90, left: 0, right: 0 }

// Only active, hydrated peers tucked on the SAME side contribute occupied Ys, minus bottom lift.
const occupied = collectOccupiedSlotYs(
  [
    peer({ side: HIDDEN_RIGHT, corner: 'tr', storedY: 134 }),
    peer({ side: HIDDEN_RIGHT, corner: 'br', storedY: 700 }),
    peer({ side: HIDDEN_LEFT, corner: 'tl', storedY: 200 }),
    peer({ active: 0, side: HIDDEN_RIGHT, corner: 'tr', storedY: 300 }),
    peer({ hydrated: 0, side: HIDDEN_RIGHT, corner: 'tr', storedY: 400 }),
  ],
  HIDDEN_RIGHT,
  20,
  50
)
assert(occupied.length === 2 && occupied[0] === 134 && occupied[1] === 650, 'collectOccupiedSlotYs filters to same-side active hydrated peers and subtracts right lift from br peer')

// Pulling a deck onto the occupied top-right saved slot shifts it into a non-overlapping lower slot.
const savedTopPeer = peer({ side: HIDDEN_RIGHT, corner: 'tr', storedY: testInsets.top + MINI_MARGIN })
const tuckedFromCollision = computeTuckedSlotTarget(
  {
    peers: [savedTopPeer],
    composerLift: sv({ left: 0, right: 0 }),
    dockedCorner: sv('tr'),
    cornerY: sv(testInsets.top + MINI_MARGIN),
  },
  HIDDEN_RIGHT,
  testScreen,
  testInsets,
  testInsets.top + MINI_MARGIN
)
assert(
  tuckedFromCollision.drawnY === savedTopPeer.tuckedTargetStoredY.get() + MINI_H + SIDE_SLOT_GAP,
  'computeTuckedSlotTarget packs colliding right-tuck directly below Saved with tight SIDE_SLOT_GAP clearance'
)

// A deck tucked in the bottom half picks a bottom corner and adds its composer lift back to storedY.
const liftRight = 220
const bottomTucked = computeTuckedSlotTarget(
  {
    peers: [savedTopPeer],
    composerLift: sv({ left: 0, right: liftRight }),
    dockedCorner: sv('br'),
    cornerY: sv(600),
  },
  HIDDEN_RIGHT,
  testScreen,
  testInsets,
  600
)
assert(bottomTucked.corner === 'br', 'bottom-half right tuck records br corner')
assert(bottomTucked.storedY === bottomTucked.drawnY + liftRight, 'storedY adds bottom right composer lift on top of drawnY')

console.log(`PIPSTACK_PASS cases=${cases}`)

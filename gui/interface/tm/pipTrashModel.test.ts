// Geometry, procedural 3D meshes, and Jolt physics throw contract for the PiP crumple & wastebasket.
// Run: bun interface/tm/pipTrashModel.test.ts

import {
  TRASH_BALL_SIZE,
  TRASH_CAN_H,
  TRASH_CAN_W,
  TRASH_HOLD_LEFT_X,
  TRASH_HOLD_MIN_Y,
  isInTrashHoldZone,
  trashCanMouth,
  trashCanRect,
  trashPeekAmount,
} from './pipTrashModel'
import {
  buildContactShadowMesh,
  buildContactShadowTextureData,
  buildCrumpledBallMesh,
  buildWastebasketLatticeMesh,
  buildWastebasketSolidMesh,
} from './pipTrashMeshes'

function assert(cond: unknown, msg: string): asserts cond {
  if (!cond) {
    console.error(`FAIL: ${msg}`)
    process.exit(1)
  }
}

const screen = { w: 402, h: 874 }
const insets = { top: 62, bottom: 34, left: 0, right: 0, safeTop: 62, safeBottom: 34 }

// 1. Pulling straight down never peeks or arms the trashcan
assert(trashPeekAmount(0, 140) === 0, 'straight downward pull never peeks trashcan')
assert(trashPeekAmount(-10, 140) === 0, 'slight left drift does not peek trashcan')
assert(!isInTrashHoldZone(0, 140, false), 'straight downward pull never enters hold zone')
assert(!isInTrashHoldZone(-40, 140, false), 'shallow left pull stays below arm threshold')

// 2. Pulling down-left ramps peek smoothly and enters hold zone with hysteresis
const midPeek = trashPeekAmount(-56, 70)
assert(midPeek > 0 && midPeek < 1, `down-left pull ramps peek smoothly (got ${midPeek})`)
assert(trashPeekAmount(-100, 110) === 1, 'deep down-left pull reaches full peek')
assert(
  isInTrashHoldZone(TRASH_HOLD_LEFT_X, TRASH_HOLD_MIN_Y, false),
  'reaching hold thresholds enters hold zone',
)
assert(
  isInTrashHoldZone(-42, TRASH_HOLD_MIN_Y - 8, true),
  'hysteresis keeps armed state alive across minor hand jitter',
)
assert(
  !isInTrashHoldZone(-20, TRASH_HOLD_MIN_Y, true),
  'returning toward center disarms trash hold zone',
)

// 3. Wastebasket placement & mouth geometry stay within bottom-left safe area
const can = trashCanRect(screen, insets)
const mouth = trashCanMouth(can)
assert(can.w === TRASH_CAN_W && can.h === TRASH_CAN_H, 'wastebasket dimensions match spec')
assert(can.x >= insets.left && can.y + can.h <= screen.h - insets.safeBottom, 'can clears safe area')
assert(mouth.x > can.x && mouth.x < can.x + can.w, 'mouth is horizontally centered in basket')
assert(TRASH_BALL_SIZE < TRASH_CAN_W * 0.72, 'paper wad fits cleanly inside wastebasket mouth')

// 4. Procedural 3D meshes are finite, non-empty, and valid indexed geometry
for (const dark of [false, true]) {
  const solid = buildWastebasketSolidMesh(dark)
  const lattice = buildWastebasketLatticeMesh(dark)
  const wad = buildCrumpledBallMesh(42, dark)
  const shadow = buildContactShadowMesh()
  const tex = buildContactShadowTextureData(dark)

  for (const [label, g] of [
    ['solid', solid],
    ['lattice', lattice],
    ['wad', wad],
    ['shadow', shadow],
  ] as const) {
    assert(g.vertices.length > 0 && g.vertices.length % 9 === 0, `${label} vertices stride is 9`)
    assert(g.indices.length > 0 && g.indices.length % 3 === 0, `${label} indices form triangles`)
    assert(Number.isFinite(g.radius) && g.radius > 0, `${label} radius is finite positive`)
    const maxIndex = g.vertices.length / 9
    for (let i = 0; i < g.indices.length; i++) {
      assert(g.indices[i]! < maxIndex, `${label} index ${i} in bounds`)
    }
  }
  assert(tex.data.byteLength === tex.width * tex.height * 4, 'shadow texture RGBA8 length matches')
}

console.log('pipTrashModel.test passed')

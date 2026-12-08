// Geometry, procedural 3D meshes, and drag-to-crumple model contracts for the PiP 3D trash experience.
// Run: bun interface/tm/pipTrashModel.test.ts

import {
  TRASH_BALL_SIZE,
  TRASH_CAN_H,
  TRASH_CAN_W,
  TRASH_DRAG_CRUMPLE_MAX,
  TRASH_HOLD_LEFT_X,
  TRASH_HOLD_MIN_Y,
  isInTrashHoldZone,
  trashCanMouth,
  trashCanRect,
  trashDragCrumple,
  trashPeekAmount,
} from './pipTrashModel'
import {
  buildContactShadowMesh,
  buildContactShadowTextureData,
  buildCrumpleCardMesh,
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

// 1. Pulling straight down never peeks, crumples, or arms the trashcan
assert(trashPeekAmount(0, 140) === 0, 'straight downward pull never peeks trashcan')
assert(trashDragCrumple(0, 140) === 0, 'straight downward pull never crumples card')
assert(trashPeekAmount(-10, 140) === 0, 'slight left drift does not peek trashcan')
assert(!isInTrashHoldZone(0, 140, false), 'straight downward pull never enters hold zone')
assert(!isInTrashHoldZone(-38, 140, false), 'shallow left pull stays below arm threshold')

// 2. Pulling down-left ramps peek & live 3D drag crumple smoothly and enters hold zone with hysteresis
const midPeek = trashPeekAmount(-60, 70)
const midCrumple = trashDragCrumple(-60, 70)
assert(midPeek > 0 && midPeek < 1, `down-left pull ramps peek smoothly (got ${midPeek})`)
assert(midCrumple > 0 && midCrumple < TRASH_DRAG_CRUMPLE_MAX, `drag crumple ramps continuously (got ${midCrumple})`)
assert(trashPeekAmount(-130, 110) === 1, 'deep down-left pull reaches full peek')
assert(
  Math.abs(trashDragCrumple(-130, 110) - TRASH_DRAG_CRUMPLE_MAX) < 1e-6,
  'deep down-left pull reaches max pre-lock drag crumple',
)
assert(
  isInTrashHoldZone(TRASH_HOLD_LEFT_X, TRASH_HOLD_MIN_Y, false),
  'reaching hold thresholds enters hold zone',
)
assert(
  isInTrashHoldZone(-36, TRASH_HOLD_MIN_Y - 8, true),
  'hysteresis keeps armed state alive across minor hand jitter',
)
assert(
  !isInTrashHoldZone(-18, TRASH_HOLD_MIN_Y, true),
  'returning toward center disarms trash hold zone',
)

// 3. Wastebasket placement & mouth geometry stay within bottom-left safe area
const can = trashCanRect(screen, insets)
const mouth = trashCanMouth(can)
assert(can.w === TRASH_CAN_W && can.h === TRASH_CAN_H, 'wastebasket dimensions match spec')
assert(can.x >= insets.left && can.y + can.h <= screen.h - insets.safeBottom, 'can clears safe area')
assert(mouth.x > can.x && mouth.x < can.x + can.w, 'mouth is horizontally centered in basket')
assert(TRASH_BALL_SIZE < TRASH_CAN_W * 0.72, 'paper wad fits cleanly inside wastebasket mouth')

// 4. Procedural 3D meshes (wastebasket + single-mesh deformable UI card) are finite & valid
const cardMesh = buildCrumpleCardMesh({
  cardW: 1.8,
  cardH: 2.9,
  cornerRadius: 0.14,
  ballRadius: 0.24,
  seed: 42,
})
const cardVertCount = cardMesh.vertices.length / 9
assert(cardVertCount === 29 * 41, `card mesh vertex count matches 28x40 grid (got ${cardVertCount})`)
assert(cardMesh.uv && cardMesh.uv.length === cardVertCount * 2, 'card mesh has per-vertex UVs')
assert(cardMesh.custom && cardMesh.custom.length === cardVertCount * 4, 'card mesh has per-vertex wad target + ridge')

// Verify flat card corners obey rounded-rect bound and wad targets stay near ballRadius
let maxFlatX = 0
let maxFlatY = 0
let maxWadR = 0
let minWadR = Infinity
for (let i = 0; i < cardVertCount; i++) {
  const vx = cardMesh.vertices[i * 9]!
  const vy = cardMesh.vertices[i * 9 + 1]!
  const vz = cardMesh.vertices[i * 9 + 2]!
  assert(vz === 0, 'flat card vertices start exactly on z=0')
  maxFlatX = Math.max(maxFlatX, Math.abs(vx))
  maxFlatY = Math.max(maxFlatY, Math.abs(vy))
  const u = cardMesh.uv![i * 2]!
  const v = cardMesh.uv![i * 2 + 1]!
  assert(u >= 0 && u <= 1 && v >= 0 && v <= 1, `uv in [0,1] (${u}, ${v})`)
  const wx = cardMesh.custom![i * 4]!
  const wy = cardMesh.custom![i * 4 + 1]!
  const wz = cardMesh.custom![i * 4 + 2]!
  const ridge = cardMesh.custom![i * 4 + 3]!
  const wr = Math.hypot(wx, wy, wz)
  maxWadR = Math.max(maxWadR, wr)
  minWadR = Math.min(minWadR, wr)
  assert(ridge >= -1 && ridge <= 1, `origami ridge in [-1,1] (got ${ridge})`)
}
assert(Math.abs(maxFlatX - 0.9) < 1e-4 && Math.abs(maxFlatY - 1.45) < 1e-4, 'flat card extents match cardW x cardH')
assert(minWadR > 0.1 && maxWadR < 0.34, `wad target radii tightly bound ballRadius (${minWadR}..${maxWadR})`)

for (const dark of [false, true]) {
  const solid = buildWastebasketSolidMesh(dark)
  const lattice = buildWastebasketLatticeMesh(dark)
  const shadow = buildContactShadowMesh()
  const tex = buildContactShadowTextureData(dark)

  for (const [label, g] of [
    ['solid', solid],
    ['lattice', lattice],
    ['card', cardMesh],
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

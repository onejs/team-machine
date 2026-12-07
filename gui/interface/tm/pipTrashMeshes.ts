// Procedural 3D meshes for the PiP open-weave metal wastebasket and crumpled paper wad.
// Pure geometry builders returning one/game Geometry buffers (9 floats/vertex: pos, normal, linear RGB).

import type { Geometry } from 'one/game'

export const CAN_UNIT_HEIGHT = 1.0
export const CAN_UNIT_TOP_R = 0.44
export const CAN_UNIT_BOT_R = 0.31
export const CAN_UNIT_RIM_TUBE_R = 0.032
export const CAN_UNIT_FLOOR_Y = 0.04

type Vec3 = readonly [number, number, number]

type MeshBuilder = {
  vertices: number[]
  indices: number[]
  uv?: number[]
}

function createBuilder(withUv = false): MeshBuilder {
  return withUv ? { vertices: [], indices: [], uv: [] } : { vertices: [], indices: [] }
}

function pushVertex(b: MeshBuilder, p: Vec3, n: Vec3, c: Vec3, uv?: readonly [number, number]): number {
  const index = b.vertices.length / 9
  b.vertices.push(p[0], p[1], p[2], n[0], n[1], n[2], c[0], c[1], c[2])
  if (b.uv && uv) b.uv.push(uv[0], uv[1])
  return index
}

function normalize(v: Vec3): Vec3 {
  const l = Math.hypot(v[0], v[1], v[2]) || 1
  return [v[0] / l, v[1] / l, v[2] / l]
}

function sub(a: Vec3, b: Vec3): Vec3 {
  return [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

function cross(a: Vec3, b: Vec3): Vec3 {
  return normalize([
    a[1] * b[2] - a[2] * b[1],
    a[2] * b[0] - a[0] * b[2],
    a[0] * b[1] - a[1] * b[0],
  ])
}

function lerp(a: number, b: number, t: number): number {
  return a + (b - a) * t
}

function lerp3(a: Vec3, b: Vec3, t: number): Vec3 {
  return [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t)]
}

function finishBuilder(b: MeshBuilder): Geometry {
  let radius = 0
  for (let i = 0; i < b.vertices.length; i += 9) {
    radius = Math.max(radius, Math.hypot(b.vertices[i]!, b.vertices[i + 1]!, b.vertices[i + 2]!))
  }
  return {
    vertices: new Float32Array(b.vertices),
    indices: new Uint32Array(b.indices),
    radius,
    ...(b.uv ? { uv: new Float32Array(b.uv) } : null),
  }
}

function canRadiusAt(y: number): number {
  const t = Math.max(0, Math.min(1, y / CAN_UNIT_HEIGHT))
  return lerp(CAN_UNIT_BOT_R, CAN_UNIT_TOP_R, t)
}

function addTorus(
  b: MeshBuilder,
  centerY: number,
  majorR: number,
  minorR: number,
  radialSegs: number,
  tubeSegs: number,
  colorOuter: Vec3,
  colorInner: Vec3,
) {
  const base = b.vertices.length / 9
  for (let i = 0; i <= radialSegs; i++) {
    const phi = (i / radialSegs) * Math.PI * 2
    const cPhi = Math.cos(phi)
    const sPhi = Math.sin(phi)
    for (let j = 0; j <= tubeSegs; j++) {
      const theta = (j / tubeSegs) * Math.PI * 2
      const cTh = Math.cos(theta)
      const sTh = Math.sin(theta)
      const r = majorR + minorR * cTh
      const x = r * cPhi
      const y = centerY + minorR * sTh
      const z = r * sPhi
      const nx = cTh * cPhi
      const ny = sTh
      const nz = cTh * sPhi
      // subtle inner-lip shading so the rolled rim reads with crisp metallic depth
      const innerMix = Math.max(0, -cTh * 0.55 - sTh * 0.25)
      pushVertex(b, [x, y, z], normalize([nx, ny, nz]), lerp3(colorOuter, colorInner, innerMix))
    }
  }
  const stride = tubeSegs + 1
  for (let i = 0; i < radialSegs; i++) {
    for (let j = 0; j < tubeSegs; j++) {
      const a = base + i * stride + j
      const aNext = base + (i + 1) * stride + j
      const b0 = a + 1
      const bNext = aNext + 1
      // outward CCW winding around the torus tube
      b.indices.push(a, b0, bNext, a, bNext, aNext)
    }
  }
}

function addFrustumBand(
  b: MeshBuilder,
  y0: number,
  y1: number,
  r0: number,
  r1: number,
  radialSegs: number,
  colorBot: Vec3,
  colorTop: Vec3,
  inward: boolean,
) {
  const base = b.vertices.length / 9
  const slope = (r0 - r1) / Math.max(0.0001, y1 - y0)
  const sign = inward ? -1 : 1
  for (let i = 0; i <= radialSegs; i++) {
    const phi = (i / radialSegs) * Math.PI * 2
    const cPhi = Math.cos(phi)
    const sPhi = Math.sin(phi)
    const n = normalize([sign * cPhi, sign * slope, sign * sPhi])
    pushVertex(b, [r0 * cPhi, y0, r0 * sPhi], n, colorBot)
    pushVertex(b, [r1 * cPhi, y1, r1 * sPhi], n, colorTop)
  }
  for (let i = 0; i < radialSegs; i++) {
    const k = base + i * 2
    if (inward) {
      b.indices.push(k, k + 1, k + 3, k, k + 3, k + 2)
    } else {
      b.indices.push(k, k + 2, k + 3, k, k + 3, k + 1)
    }
  }
}

function addDisc(
  b: MeshBuilder,
  y: number,
  radius: number,
  radialSegs: number,
  colorCenter: Vec3,
  colorEdge: Vec3,
  faceUp: boolean,
) {
  const n: Vec3 = faceUp ? [0, 1, 0] : [0, -1, 0]
  const center = pushVertex(b, [0, y, 0], n, colorCenter)
  const ringBase = b.vertices.length / 9
  for (let i = 0; i <= radialSegs; i++) {
    const phi = (i / radialSegs) * Math.PI * 2
    pushVertex(b, [radius * Math.cos(phi), y, radius * Math.sin(phi)], n, colorEdge)
  }
  for (let i = 0; i < radialSegs; i++) {
    if (faceUp) {
      b.indices.push(center, ringBase + i + 1, ringBase + i)
    } else {
      b.indices.push(center, ringBase + i, ringBase + i + 1)
    }
  }
}

/**
 * Solid brushed-metal frame of the architectural wastebasket:
 * rolled top rim torus, upper collar (outer + inner lining), stiffening hoops,
 * weighted solid base skirt, and recessed interior floor.
 */
export function buildWastebasketSolidMesh(dark: boolean): Geometry {
  const b = createBuilder()
  const rimOuter: Vec3 = dark ? [0.36, 0.39, 0.46] : [0.76, 0.79, 0.84]
  const rimInner: Vec3 = dark ? [0.10, 0.11, 0.14] : [0.34, 0.37, 0.42]
  const collarOuter: Vec3 = dark ? [0.24, 0.27, 0.33] : [0.66, 0.69, 0.74]
  const collarDark: Vec3 = dark ? [0.14, 0.16, 0.20] : [0.48, 0.51, 0.57]
  const innerWallTop: Vec3 = dark ? [0.07, 0.08, 0.10] : [0.26, 0.28, 0.33]
  const innerWallBot: Vec3 = dark ? [0.03, 0.035, 0.045] : [0.14, 0.16, 0.19]
  const baseOuter: Vec3 = dark ? [0.20, 0.23, 0.28] : [0.58, 0.61, 0.67]
  const floorCenter: Vec3 = dark ? [0.04, 0.045, 0.055] : [0.20, 0.22, 0.26]
  const floorEdge: Vec3 = dark ? [0.02, 0.022, 0.03] : [0.12, 0.14, 0.17]

  const radial = 40

  // 1. Rolled top lip torus
  addTorus(b, CAN_UNIT_HEIGHT - 0.01, CAN_UNIT_TOP_R, CAN_UNIT_RIM_TUBE_R, radial, 14, rimOuter, rimInner)

  // 2. Upper brushed-metal collar (outer + inner lining for physical wall thickness)
  const collarBotY = 0.855
  const collarTopY = CAN_UNIT_HEIGHT - 0.015
  const wallThick = 0.022
  addFrustumBand(
    b,
    collarBotY,
    collarTopY,
    canRadiusAt(collarBotY) + 0.004,
    canRadiusAt(collarTopY) + 0.004,
    radial,
    collarDark,
    collarOuter,
    false,
  )
  addFrustumBand(
    b,
    collarBotY,
    collarTopY,
    canRadiusAt(collarBotY) - wallThick,
    canRadiusAt(collarTopY) - wallThick,
    radial,
    innerWallBot,
    innerWallTop,
    true,
  )
  // bottom underside lip of upper collar
  addFrustumBand(
    b,
    collarBotY,
    collarBotY,
    canRadiusAt(collarBotY) - wallThick,
    canRadiusAt(collarBotY) + 0.004,
    radial,
    collarDark,
    collarDark,
    true,
  )

  // 3. Two slim horizontal stiffening hoops around the open wire mesh
  for (const hoopY of [0.36, 0.61]) {
    addTorus(b, hoopY, canRadiusAt(hoopY) - 0.002, 0.010, 36, 8, collarOuter, innerWallTop)
  }

  // 4. Weighted solid tapered base skirt + chamfered foot + recessed interior floor
  const baseTopY = 0.115
  const footY = 0.015
  addFrustumBand(
    b,
    footY,
    baseTopY,
    canRadiusAt(footY) + 0.004,
    canRadiusAt(baseTopY) + 0.004,
    radial,
    collarDark,
    baseOuter,
    false,
  )
  // bottom chamfer bevel
  addFrustumBand(
    b,
    0,
    footY,
    CAN_UNIT_BOT_R - 0.016,
    canRadiusAt(footY) + 0.004,
    radial,
    innerWallBot,
    collarDark,
    false,
  )
  // inner base wall down to floor
  addFrustumBand(
    b,
    CAN_UNIT_FLOOR_Y,
    baseTopY,
    canRadiusAt(CAN_UNIT_FLOOR_Y) - wallThick,
    canRadiusAt(baseTopY) - wallThick,
    radial,
    innerWallBot,
    innerWallTop,
    true,
  )
  // upper rim of base skirt
  addTorus(b, baseTopY, canRadiusAt(baseTopY) - 0.006, 0.012, 36, 8, collarOuter, innerWallTop)
  // interior floor + underside cap
  addDisc(b, CAN_UNIT_FLOOR_Y, canRadiusAt(CAN_UNIT_FLOOR_Y) - wallThick + 0.004, radial, floorCenter, floorEdge, true)
  addDisc(b, 0, CAN_UNIT_BOT_R - 0.016, radial, floorEdge, floorEdge, false)

  return finishBuilder(b)
}

function addHelicalWire(
  b: MeshBuilder,
  startPhi: number,
  twistRad: number,
  yStart: number,
  yEnd: number,
  steps: number,
  halfW: number,
  halfD: number,
  colorOuter: Vec3,
  colorInner: Vec3,
) {
  // 4-sided diamond-section metallic wire along the tapered frustum
  const base = b.vertices.length / 9
  for (let s = 0; s <= steps; s++) {
    const t = s / steps
    const y = lerp(yStart, yEnd, t)
    const r = canRadiusAt(y) - 0.006
    const phi = startPhi + twistRad * t
    const cPhi = Math.cos(phi)
    const sPhi = Math.sin(phi)
    const center: Vec3 = [r * cPhi, y, r * sPhi]
    const radialOut = normalize([cPhi, (CAN_UNIT_BOT_R - CAN_UNIT_TOP_R) / CAN_UNIT_HEIGHT, sPhi])
    // tangent along helix
    const dr = CAN_UNIT_TOP_R - CAN_UNIT_BOT_R
    const dy = yEnd - yStart
    const dPhi = twistRad
    const tangent = normalize([
      dr * cPhi - r * dPhi * sPhi,
      dy,
      dr * sPhi + r * dPhi * cPhi,
    ])
    const side = cross(tangent, radialOut)

    const pOut: Vec3 = [center[0] + radialOut[0] * halfD, center[1] + radialOut[1] * halfD, center[2] + radialOut[2] * halfD]
    const pRight: Vec3 = [center[0] + side[0] * halfW, center[1] + side[1] * halfW, center[2] + side[2] * halfW]
    const pIn: Vec3 = [center[0] - radialOut[0] * halfD, center[1] - radialOut[1] * halfD, center[2] - radialOut[2] * halfD]
    const pLeft: Vec3 = [center[0] - side[0] * halfW, center[1] - side[1] * halfW, center[2] - side[2] * halfW]

    const nIn: Vec3 = [-radialOut[0], -radialOut[1], -radialOut[2]]
    const nLeft: Vec3 = [-side[0], -side[1], -side[2]]

    pushVertex(b, pOut, radialOut, colorOuter)
    pushVertex(b, pRight, side, lerp3(colorOuter, colorInner, 0.35))
    pushVertex(b, pIn, nIn, colorInner)
    pushVertex(b, pLeft, nLeft, lerp3(colorOuter, colorInner, 0.35))
  }
  for (let s = 0; s < steps; s++) {
    const k0 = base + s * 4
    const k1 = k0 + 4
    for (let f = 0; f < 4; f++) {
      const fNext = (f + 1) % 4
      const a0 = k0 + f
      const a1 = k0 + fNext
      const b0 = k1 + f
      const b1 = k1 + fNext
      b.indices.push(a0, a1, b1, a0, b1, b0)
    }
  }
}

/**
 * Open-weave crisscross metallic wire-mesh wall between the solid base and upper collar.
 */
export function buildWastebasketLatticeMesh(dark: boolean): Geometry {
  const b = createBuilder()
  const wireOuter: Vec3 = dark ? [0.22, 0.25, 0.31] : [0.58, 0.61, 0.67]
  const wireInner: Vec3 = dark ? [0.06, 0.07, 0.09] : [0.24, 0.26, 0.31]

  const strands = 18
  const twist = (Math.PI * 2) * (3.0 / strands)
  const yStart = 0.11
  const yEnd = 0.86
  const steps = 10

  for (let i = 0; i < strands; i++) {
    const phi = (i / strands) * Math.PI * 2
    addHelicalWire(b, phi, twist, yStart, yEnd, steps, 0.0115, 0.0085, wireOuter, wireInner)
    addHelicalWire(b, phi, -twist, yStart, yEnd, steps, 0.0115, 0.0085, wireOuter, wireInner)
  }

  return finishBuilder(b)
}

/**
 * Unit-radius flat-shaded 3D crumpled paper wad (2x subdivided icosahedron = 320 crisp facets).
 * Non-orthogonal seeded crease planes deform the surface into sharp origami paper folds with
 * baked crease-valley AO and subtle card-content paper variation.
 */
export function buildCrumpledBallMesh(seed: number, dark: boolean): Geometry {
  // base icosahedron
  const t = (1 + Math.sqrt(5)) / 2
  const rawVerts: Vec3[] = (
    [
      [-1, t, 0], [1, t, 0], [-1, -t, 0], [1, -t, 0],
      [0, -1, t], [0, 1, t], [0, -1, -t], [0, 1, -t],
      [t, 0, -1], [t, 0, 1], [-t, 0, -1], [-t, 0, 1],
    ] as readonly Vec3[]
  ).map(normalize)

  let faces: [number, number, number][] = [
    [0, 11, 5], [0, 5, 1], [0, 1, 7], [0, 7, 10], [0, 10, 11],
    [1, 5, 9], [5, 11, 4], [11, 10, 2], [10, 7, 6], [7, 1, 8],
    [3, 9, 4], [3, 4, 2], [3, 2, 6], [3, 6, 8], [3, 8, 9],
    [4, 9, 5], [2, 4, 11], [6, 2, 10], [8, 6, 7], [9, 8, 1],
  ]

  const verts = [...rawVerts]
  const midpointCache = new Map<string, number>()
  const midpoint = (a: number, b: number): number => {
    const key = a < b ? `${a}:${b}` : `${b}:${a}`
    const hit = midpointCache.get(key)
    if (hit !== undefined) return hit
    const va = verts[a]!
    const vb = verts[b]!
    const idx = verts.length
    verts.push(normalize([(va[0] + vb[0]) * 0.5, (va[1] + vb[1]) * 0.5, (va[2] + vb[2]) * 0.5]))
    midpointCache.set(key, idx)
    return idx
  }

  // 2 subdivisions -> 320 sharp faceted triangles
  for (let subIter = 0; subIter < 2; subIter++) {
    const next: [number, number, number][] = []
    for (const [a, b, c] of faces) {
      const ab = midpoint(a, b)
      const bc = midpoint(b, c)
      const ca = midpoint(c, a)
      next.push([a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca])
    }
    faces = next
  }

  // seeded deterministic crease planes
  let rng = (Math.floor(Math.abs(seed) * 9973) + 1337) >>> 0
  const rand = () => {
    rng = (rng * 1664525 + 1013904223) >>> 0
    return rng / 4294967296
  }

  const planes: { axis: Vec3; freq: number; phase: number; weight: number }[] = [
    { axis: normalize([0.62, 0.55, 0.56]), freq: 1.25, phase: rand() * 6.28, weight: 0.24 },
    { axis: normalize([-0.71, 0.48, 0.51]), freq: 1.45, phase: rand() * 6.28, weight: 0.21 },
    { axis: normalize([0.33, -0.82, 0.47]), freq: 1.65, phase: rand() * 6.28, weight: 0.18 },
    { axis: normalize([-0.44, -0.39, 0.81]), freq: 2.05, phase: rand() * 6.28, weight: 0.15 },
    { axis: normalize([0.84, -0.27, -0.47]), freq: 2.35, phase: rand() * 6.28, weight: 0.12 },
    { axis: normalize([-0.22, 0.78, -0.58]), freq: 2.75, phase: rand() * 6.28, weight: 0.10 },
  ]

  // pinch two deep thumb indents for organic hand-crushed asymmetry
  const indentA = normalize([rand() - 0.5, rand() - 0.5, rand() - 0.5])
  const indentB = normalize([rand() - 0.5, rand() - 0.5, rand() - 0.5])

  const displaced: Vec3[] = []
  const heights: number[] = []
  for (const v of verts) {
    let h = 0
    for (const pl of planes) {
      const u = (v[0] * pl.axis[0] + v[1] * pl.axis[1] + v[2] * pl.axis[2]) * pl.freq + pl.phase
      const f = u - Math.floor(u)
      // sharp origami ridge profile
      const tri = 1 - Math.abs(f * 2 - 1)
      h += tri * pl.weight
    }
    const dA = Math.max(0, v[0] * indentA[0] + v[1] * indentA[1] + v[2] * indentA[2] - 0.45)
    const dB = Math.max(0, v[0] * indentB[0] + v[1] * indentB[1] + v[2] * indentB[2] - 0.50)
    const pinch = (dA * dA + dB * dB) * 0.55
    const r = Math.max(0.58, 0.72 + h * 0.44 - pinch)
    // slight non-spherical squash so the silhouette is unmistakably wadded paper
    displaced.push([v[0] * r * 1.07, v[1] * r * 0.93, v[2] * r * 1.02])
    heights.push(Math.max(0, Math.min(1, (r - 0.64) / 0.48)))
  }

  const b = createBuilder()
  // crisp high-contrast origami facets: deep crease valleys vs bright folded ridges
  const valleyColor: Vec3 = dark ? [0.07, 0.08, 0.11] : [0.34, 0.36, 0.40]
  const ridgeColor: Vec3 = dark ? [0.46, 0.50, 0.58] : [0.92, 0.91, 0.89]
  const inkTint: Vec3 = dark ? [0.15, 0.24, 0.38] : [0.56, 0.64, 0.76]

  for (let fi = 0; fi < faces.length; fi++) {
    const [ia, ib, ic] = faces[fi]!
    const pa = displaced[ia]!
    const pb = displaced[ib]!
    const pc = displaced[ic]!
    const n = cross(sub(pb, pa), sub(pc, pa))
    const avgH = (heights[ia]! + heights[ib]! + heights[ic]!) / 3
    // deterministic subtle "printed card content" variation across paper facets
    const facetHash = Math.sin((fi + 1) * 12.9898 + seed * 78.233) * 43758.5453
    const fRand = facetHash - Math.floor(facetHash)
    let col = lerp3(valleyColor, ridgeColor, Math.pow(avgH, 0.85))
    if (fRand > 0.76) {
      col = lerp3(col, inkTint, 0.38)
    }
    const i0 = pushVertex(b, pa, n, col)
    pushVertex(b, pb, n, col)
    pushVertex(b, pc, n, col)
    b.indices.push(i0, i0 + 1, i0 + 2)
  }

  return finishBuilder(b)
}

/**
 * Grounded soft contact-shadow quad sitting directly beneath the wastebasket base.
 */
export function buildContactShadowMesh(radius = 0.56): Geometry {
  const b = createBuilder(true)
  const n: Vec3 = [0, 1, 0]
  const c: Vec3 = [1, 1, 1]
  const y = -0.004
  const i0 = pushVertex(b, [-radius, y, radius], n, c, [0, 1])
  pushVertex(b, [radius, y, radius], n, c, [1, 1])
  pushVertex(b, [radius, y, -radius], n, c, [1, 0])
  pushVertex(b, [-radius, y, -radius], n, c, [0, 0])
  b.indices.push(i0, i0 + 1, i0 + 2, i0, i0 + 2, i0 + 3)
  return finishBuilder(b)
}

/**
 * Generates a 64x64 smooth radial Gaussian shadow RGBA8 texture for the wastebasket floor shadow.
 */
export function buildContactShadowTextureData(dark: boolean): {
  width: number
  height: number
  data: Uint8Array<ArrayBuffer>
} {
  const size = 64
  const data = new Uint8Array(new ArrayBuffer(size * size * 4))
  const peakAlpha = dark ? 0.62 : 0.34
  for (let y = 0; y < size; y++) {
    const ny = (y / (size - 1)) * 2 - 1
    for (let x = 0; x < size; x++) {
      const nx = (x / (size - 1)) * 2 - 1
      const r2 = nx * nx + ny * ny
      // sharper core directly under the base + soft outer penumbra
      const core = Math.exp(-r2 * 4.8) * 0.68
      const halo = Math.exp(-r2 * 1.9) * 0.32
      const edgeFade = Math.max(0, 1 - Math.max(0, (Math.sqrt(r2) - 0.72) / 0.28))
      const a = Math.max(0, Math.min(1, (core + halo) * edgeFade * peakAlpha))
      const off = (y * size + x) * 4
      data[off] = 0
      data[off + 1] = 0
      data[off + 2] = 0
      data[off + 3] = Math.round(a * 255)
    }
  }
  return { width: size, height: size, data }
}

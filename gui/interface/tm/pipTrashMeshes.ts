// Procedural 3D meshes for the PiP open-weave metal wastebasket and single-mesh
// deformable 3D UI card -> crumpled paper wad geometry.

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
  custom?: number[]
}

function createBuilder(withUv = false, withCustom = false): MeshBuilder {
  return {
    vertices: [],
    indices: [],
    ...(withUv ? { uv: [] } : null),
    ...(withCustom ? { custom: [] } : null),
  }
}

function pushVertex(
  b: MeshBuilder,
  p: Vec3,
  n: Vec3,
  c: Vec3,
  uv?: readonly [number, number],
  custom?: readonly [number, number, number, number],
): number {
  const index = b.vertices.length / 9
  b.vertices.push(p[0], p[1], p[2], n[0], n[1], n[2], c[0], c[1], c[2])
  if (b.uv && uv) b.uv.push(uv[0], uv[1])
  if (b.custom && custom) b.custom.push(custom[0], custom[1], custom[2], custom[3])
  return index
}

function normalize(v: Vec3): Vec3 {
  const l = Math.hypot(v[0], v[1], v[2]) || 1
  return [v[0] / l, v[1] / l, v[2] / l]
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

function finishBuilder(b: MeshBuilder, minRadius = 0): Geometry {
  let radius = minRadius
  for (let i = 0; i < b.vertices.length; i += 9) {
    radius = Math.max(radius, Math.hypot(b.vertices[i]!, b.vertices[i + 1]!, b.vertices[i + 2]!))
  }
  return {
    vertices: new Float32Array(b.vertices),
    indices: new Uint32Array(b.indices),
    radius,
    ...(b.uv ? { uv: new Float32Array(b.uv) } : null),
    ...(b.custom ? { custom: new Float32Array(b.custom) } : null),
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

  addTorus(b, CAN_UNIT_HEIGHT - 0.01, CAN_UNIT_TOP_R, CAN_UNIT_RIM_TUBE_R, radial, 14, rimOuter, rimInner)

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

  for (const hoopY of [0.36, 0.61]) {
    addTorus(b, hoopY, canRadiusAt(hoopY) - 0.002, 0.010, 36, 8, collarOuter, innerWallTop)
  }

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
  addTorus(b, baseTopY, canRadiusAt(baseTopY) - 0.006, 0.012, 36, 8, collarOuter, innerWallTop)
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

export type CrumpleCardMeshOptions = {
  cardW: number
  cardH: number
  cornerRadius: number
  ballRadius: number
  seed: number
  cols?: number
  rows?: number
}

/**
 * Single continuous 3D deformable mesh for the live UI card -> crumpled paper wad.
 * - `vertices`: exact rounded-rect flat card coordinates in world meters at crumple=0
 * - `uv`: distortion-free 0..1 coordinates matching the captured UI card texture
 * - `custom`: [wadX, wadY, wadZ, origamiRidge] in world meters for GPU vertex morphing
 * Alternating diagonal triangles ensure isotropic sharp origami facets in every fold direction.
 */
export function buildCrumpleCardMesh({
  cardW,
  cardH,
  cornerRadius,
  ballRadius,
  seed,
  cols = 28,
  rows = 40,
}: CrumpleCardMeshOptions): Geometry {
  const halfW = Math.max(0.01, cardW * 0.5)
  const halfH = Math.max(0.01, cardH * 0.5)
  const rCorner = Math.max(0, Math.min(cornerRadius, halfW * 0.45, halfH * 0.45))
  const innerX = halfW - rCorner
  const innerY = halfH - rCorner

  let rng = (Math.floor(Math.abs(seed) * 9973) + 1337) >>> 0
  const rand = () => {
    rng = (rng * 1664525 + 1013904223) >>> 0
    return rng / 4294967296
  }

  // 6 non-orthogonal 3D origami crease planes for crisp hand-crushed paper geometry
  const planes: { axis: Vec3; freq: number; phase: number; weight: number }[] = [
    { axis: normalize([0.62, 0.55, 0.56]), freq: 1.25, phase: rand() * 6.283, weight: 0.24 },
    { axis: normalize([-0.71, 0.48, 0.51]), freq: 1.48, phase: rand() * 6.283, weight: 0.21 },
    { axis: normalize([0.33, -0.82, 0.47]), freq: 1.72, phase: rand() * 6.283, weight: 0.18 },
    { axis: normalize([-0.44, -0.39, 0.81]), freq: 2.08, phase: rand() * 6.283, weight: 0.15 },
    { axis: normalize([0.84, -0.27, -0.47]), freq: 2.38, phase: rand() * 6.283, weight: 0.12 },
    { axis: normalize([-0.22, 0.78, -0.58]), freq: 2.82, phase: rand() * 6.283, weight: 0.10 },
  ]

  // 3 sheet-space diagonal crease lines so real 3D origami folds buckle right across the card during drag
  const sheetFolds = [
    { ax: 0.78, ay: 0.62, freq: 1.65, phase: rand() * 6.283, weight: 0.44 },
    { ax: -0.64, ay: 0.77, freq: 2.15, phase: rand() * 6.283, weight: 0.34 },
    { ax: 0.31, ay: -0.95, freq: 2.75, phase: rand() * 6.283, weight: 0.22 },
  ]

  // two deep thumb indents for organic hand-crushed asymmetry
  const indentA = normalize([rand() - 0.5, rand() - 0.5, 0.35 + rand() * 0.65])
  const indentB = normalize([rand() - 0.5, rand() - 0.5, -0.35 - rand() * 0.65])
  const swirlSign = rand() > 0.5 ? 1 : -1
  const swirlPhase = rand() * 6.283

  const b = createBuilder(true, true)
  const flatN: Vec3 = [0, 0, 1]
  const white: Vec3 = [1, 1, 1]

  for (let row = 0; row <= rows; row++) {
    const sy = 1 - (row / rows) * 2
    for (let col = 0; col <= cols; col++) {
      const sx = (col / cols) * 2 - 1
      let x = sx * halfW
      let y = sy * halfH

      // project outer corner grid cells onto the exact rounded-rect boundary so hardware MSAA
      // anti-aliases the card's rounded corners cleanly with alpha:'opaque' (zero alpha-test jaggies)
      const ax = Math.abs(x)
      const ay = Math.abs(y)
      if (rCorner > 1e-5 && ax > innerX && ay > innerY) {
        const dx = ax - innerX
        const dy = ay - innerY
        const dSq = Math.max(dx, dy)
        const dRad = Math.hypot(dx, dy)
        if (dRad > 1e-6) {
          const s = dSq / dRad
          x = Math.sign(x) * (innerX + dx * s)
          y = Math.sign(y) * (innerY + dy * s)
        }
      }

      const u = Math.max(0, Math.min(1, x / cardW + 0.5))
      const v = Math.max(0, Math.min(1, 0.5 - y / cardH))

      // normalized card coordinates (-1..1) for azimuthal sphere wrapping into the 3D crumpled wad
      const nx = x / halfW
      const ny = y / halfH
      const rCirc = Math.hypot(nx, ny)
      const rSq = Math.max(Math.abs(nx), Math.abs(ny))
      const rho = Math.min(1.06, rCirc * 0.70 + rSq * 0.30)
      const phi0 = Math.atan2(ny, nx)
      const phi =
        phi0 +
        swirlSign * (0.44 * Math.sin(phi0 * 2.0 + swirlPhase) * rho + 0.24 * rho * rho)
      // wrap center -> front (+Z), mid-card -> equator, edges/corners -> tucked on back (-Z)
      const theta = Math.min(Math.PI * 0.935, rho * Math.PI * 0.90)
      const sinTh = Math.sin(theta)
      const dir: Vec3 = [sinTh * Math.cos(phi), sinTh * Math.sin(phi), Math.cos(theta)]

      let h3d = 0
      for (const pl of planes) {
        const proj = (dir[0] * pl.axis[0] + dir[1] * pl.axis[1] + dir[2] * pl.axis[2]) * pl.freq + pl.phase
        const frac = proj - Math.floor(proj)
        const tri = 1 - Math.abs(frac * 2 - 1)
        h3d += tri * pl.weight
      }

      let hSheet = 0
      for (const sf of sheetFolds) {
        const proj = (nx * sf.ax + ny * sf.ay) * sf.freq + sf.phase
        const frac = proj - Math.floor(proj)
        const tri = 1 - Math.abs(frac * 2 - 1)
        hSheet += tri * sf.weight
      }

      const dA = Math.max(0, dir[0] * indentA[0] + dir[1] * indentA[1] + dir[2] * indentA[2] - 0.44)
      const dB = Math.max(0, dir[0] * indentB[0] + dir[1] * indentB[1] + dir[2] * indentB[2] - 0.48)
      const pinch = (dA * dA + dB * dB) * 0.58

      const radScale = Math.max(0.56, Math.min(1.18, 0.70 + h3d * 0.48 - pinch))
      const wadX = dir[0] * ballRadius * radScale * 1.07
      const wadY = dir[1] * ballRadius * radScale * 0.94
      const wadZ = dir[2] * ballRadius * radScale * 1.02

      // signed ridge (-1 = deep crease valley, +1 = sharp raised origami ridge)
      const combinedH = h3d * 0.58 + hSheet * 0.42
      const ridge = Math.max(-1, Math.min(1, (combinedH - 0.48) * 2.5 - pinch * 1.8))

      pushVertex(b, [x, y, 0], flatN, white, [u, v], [wadX, wadY, wadZ, ridge])
    }
  }

  const stride = cols + 1
  for (let row = 0; row < rows; row++) {
    for (let col = 0; col < cols; col++) {
      const tl = row * stride + col
      const tr = tl + 1
      const bl = tl + stride
      const br = bl + 1
      // alternating checkerboard diagonals for isotropic origami diamond facets, CCW facing +Z
      if (((row + col) & 1) === 0) {
        b.indices.push(tl, bl, br, tl, br, tr)
      } else {
        b.indices.push(tl, bl, tr, tr, bl, br)
      }
    }
  }

  return finishBuilder(b, Math.hypot(halfW, halfH) * 1.25)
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

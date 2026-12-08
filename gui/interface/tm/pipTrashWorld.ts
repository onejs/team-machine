// 3D one/game + Jolt physics world for the real 3D deformable PiP UI card -> crumpled paper wad
// and open-weave metallic wastebasket. One mesh, one captured UI texture, zero cross-fades.

import { Assets, Math3D, Scene, World, type Vec3, type Vec4 } from 'one/game'
import { Physics } from 'one/game/physics'
import type { Insets, Screen } from './floatingCardGeometry'
import {
  CAN_UNIT_BOT_R,
  CAN_UNIT_FLOOR_Y,
  CAN_UNIT_HEIGHT,
  CAN_UNIT_RIM_TUBE_R,
  CAN_UNIT_TOP_R,
  buildContactShadowMesh,
  buildContactShadowTextureData,
  buildCrumpleCardMesh,
  buildWastebasketLatticeMesh,
  buildWastebasketSolidMesh,
} from './pipTrashMeshes'
import { TRASH_BALL_SIZE, trashCanRect } from './pipTrashModel'
import { pipCardCrumpleSurface, pipCardCrumpleVertex } from './pipTrashShaders'

type WorldInstance = ReturnType<typeof World.create>
type TransformCursor = { position: Vec3; rotation: Vec4; scale: Vec3 }
type SkyCursor = { zenith: Vec3; horizon: Vec3; ground: Vec3 }
type ModelCursor = { mesh: number; material: number; custom: Vec4 }

function transformOf(world: WorldInstance, id: number): TransformCursor {
  return world.entity(id).get(Scene.Transform) as TransformCursor
}

function skyOf(world: WorldInstance, id: number): SkyCursor {
  return world.entity(id).get(Scene.Sky) as SkyCursor
}

function modelOf(world: WorldInstance, id: number): ModelCursor {
  return world.entity(id).get(Scene.Model) as ModelCursor
}

const CAM_Z = 10
const CAM_FOV = 0.62 // ~35.5 deg vertical FOV: natural top-down peek into bottom-left mouth
const GRAVITY_Y = -18.5
const COLLIDER_SEGMENTS = 12
const MAX_THROW_VX = 9.5
const MAX_THROW_VY = 12.5
const CATCH_HOLD_SEC = 0.56
const MISS_SETTLE_SEC = 0.28
const MAX_FLIGHT_SEC = 2.6
// how far from the ball's center (in ball radii) a finger still catches it in flight
const CATCH_REACH = 2.6

export type PipTrashWorldEvent =
  | { type: 'rimHit'; impulse: number }
  | { type: 'wallHit'; impulse: number; inside: boolean }
  | { type: 'caught'; swish: boolean }
  | { type: 'cardPresented' }
  | { type: 'unfolded' }
  | { type: 'settled'; outcome: 'caught' | 'missed'; swish: boolean; hadRimHit: boolean }

export type PipTrashWorldMetrics = {
  worldW: number
  worldH: number
  ptsPerMeter: number
  canX: number
  canBaseY: number
  canScale: number
  canRimY: number
  mouthR: number
  ballVisualR: number
  ballColliderR: number
}

export type PipTrashCardRect = {
  x: number
  y: number
  w: number
  h: number
}

export type PipTrashCardDragState = {
  peek: number
  crumpleTarget: number
  armed: boolean
  centerX: number
  centerY: number
  scale: number
  bendX: number
  bendY: number
  rotX: number
  rotY: number
  rotZ: number
}

export function computeTrashWorldMetrics(screen: Screen, dockInsets: Insets): PipTrashWorldMetrics {
  const safeW = Math.max(1, screen.w)
  const safeH = Math.max(1, screen.h)
  const worldH = 2 * CAM_Z * Math.tan(CAM_FOV * 0.5)
  const worldW = worldH * (safeW / safeH)
  const ptsPerMeter = safeH / worldH
  const rect = trashCanRect(screen, dockInsets)
  const canScale = rect.h / (ptsPerMeter * CAN_UNIT_HEIGHT)
  const canX = ((rect.x + rect.w * 0.5) / safeW - 0.5) * worldW
  const canBaseY = (0.5 - (rect.y + rect.h) / safeH) * worldH
  const canRimY = canBaseY + CAN_UNIT_HEIGHT * canScale
  const mouthR = CAN_UNIT_TOP_R * canScale
  const ballVisualR = (TRASH_BALL_SIZE * 0.5) / ptsPerMeter
  const ballColliderR = ballVisualR * 0.84
  return {
    worldW,
    worldH,
    ptsPerMeter,
    canX,
    canBaseY,
    canScale,
    canRimY,
    mouthR,
    ballVisualR,
    ballColliderR,
  }
}

export function screenToWorldPoint(
  screenX: number,
  screenY: number,
  screen: Screen,
  metrics: PipTrashWorldMetrics,
): [number, number, number] {
  const wx = (screenX / Math.max(1, screen.w) - 0.5) * metrics.worldW
  const wy = (0.5 - screenY / Math.max(1, screen.h)) * metrics.worldH
  return [wx, wy, 0]
}

export type PipTrashWorldController = {
  world: WorldInstance
  camera: number
  updateLayout: (screen: Screen, dockInsets: Insets) => void
  setDark: (dark: boolean) => void
  setCardSnapshot: (
    image: ImageBitmap,
    rect: PipTrashCardRect,
    cornerRadiusPts: number,
    seed: number,
  ) => void
  hasCardSnapshot: () => boolean
  updateCardDrag: (state: PipTrashCardDragState) => void
  cancelCardDrag: () => void
  launchThrow: (request: {
    startX: number
    startY: number
    vx: number
    vy: number
    waitForPresent?: boolean
  }) => void
  // a finger catches the ball in flight; it becomes the held wad again until the next launchThrow.
  catchBall: (screenX: number, screenY: number) => boolean
  moveCaughtBall: (screenX: number, screenY: number) => void
  notifyPresented: () => void
  reset: () => void
  setPaused: (paused: boolean) => void
  isSimulating: () => boolean
  dispose: () => void
}

type WorldPhase = 'idle' | 'dragging' | 'unfolding' | 'flying' | 'caughtHold' | 'missOutro' | 'slidingOut'

function buildFallbackCardTextureData(dark: boolean) {
  const data = new Uint8Array(new ArrayBuffer(4))
  const v = dark ? 44 : 242
  data[0] = v
  data[1] = v
  data[2] = dark ? 52 : 244
  data[3] = 255
  return { width: 1, height: 1, data }
}

export function createPipTrashWorld({
  screen: initialScreen,
  dockInsets: initialInsets,
  dark: initialDark,
  onEvent,
}: {
  screen: Screen
  dockInsets: Insets
  dark: boolean
  onEvent: (event: PipTrashWorldEvent) => void
}): PipTrashWorldController {
  const world = World.create()
  world.use(Scene.defaults(), Physics.plugin({ gravity: [0, GRAVITY_Y, 0] }))

  let screen = initialScreen
  let dockInsets = initialInsets
  let dark = initialDark
  let metrics = computeTrashWorldMetrics(screen, dockInsets)

  const camera = world.spawn(
    Scene.Transform(Scene.lookAt([0, 0, CAM_Z], [0, 0, 0])),
    Scene.PerspectiveCamera({ fov: CAM_FOV, near: 0.1, far: 60 }),
    Scene.Camera({ clear: 'color', clearColor: [0, 0, 0, 0] }),
  )

  // Studio environment + lighting for the 3D wire-mesh wastebasket
  const volumeEntity = world.spawn(
    Scene.Volume(),
    Scene.Sky({
      zenith: dark ? [0.18, 0.22, 0.30] : [0.72, 0.78, 0.88],
      horizon: dark ? [0.42, 0.46, 0.54] : [0.94, 0.95, 0.97],
      ground: dark ? [0.05, 0.06, 0.08] : [0.34, 0.36, 0.40],
      clouds: 0,
    }),
    Scene.Ambient({ color: [0.94, 0.96, 1.0], intensity: dark ? 240 : 420, hemisphere: true }),
    Scene.EnvironmentLight({ diffuse: 0.32, specular: 1.05, intensity: dark ? 0.52 : 0.44 }),
    Scene.Tonemap(),
  )

  // 3-point studio lighting: directional key with PCF shadow, crisp cool rim light, gentle warm fill
  world.spawn(
    Scene.Transform({ rotation: Scene.aim([-0.46, -0.76, -0.45]) }),
    Scene.DirectionalLight({ color: [1.0, 0.985, 0.96], illuminance: 2450 }),
    Scene.Shadow({ size: 1024, filter: 'pcf', softness: 1.4 }),
    Scene.ShadowBounds({ center: [metrics.canX, metrics.canBaseY + 0.6, 0], radius: 3.8 }),
  )
  world.spawn(
    Scene.Transform({ rotation: Scene.aim([0.68, -0.34, -0.65]) }),
    Scene.DirectionalLight({ color: [0.76, 0.86, 1.0], illuminance: 1050 }),
  )
  world.spawn(
    Scene.Transform({ rotation: Scene.aim([0.15, 0.38, -0.91]) }),
    Scene.DirectionalLight({ color: [0.96, 0.93, 0.90], illuminance: 360 }),
  )

  // Wastebasket metallic materials
  const solidMat = Scene.material({
    metalness: 0.86,
    roughness: 0.26,
    clearcoat: 0.24,
    clearcoatRoughness: 0.16,
    environmentIntensity: 1.35,
  })
  const latticeMat = Scene.material({
    metalness: 0.88,
    roughness: 0.30,
    environmentIntensity: 1.25,
  })

  // Real 3D deformable UI card material:
  // tonemapped:false + shading:'unlit' + custom TypeGPU vertex & surface hooks ->
  // 100% pixel-exact sRGB UI match at crumple=0, razor-sharp 3D origami facets as crumple ramps 0..1,
  // full Z-buffer depth testing against the 3D wire-mesh wastebasket, and real shadow casting!
  const fallbackCardTex = Scene.texture(buildFallbackCardTextureData(dark), {
    colorSpace: 'srgb',
    mipmaps: false,
  })
  let liveCardTex = 0
  let liveCardImage: ImageBitmap | undefined
  const cardMat = Scene.material({
    shading: 'unlit',
    tonemapped: false,
    alpha: 'opaque',
    depthWrite: true,
    doubleSided: true,
    colorTexture: fallbackCardTex,
    roughness: dark ? 1.0 : 0.0,
    vertex: pipCardCrumpleVertex,
    surface: pipCardCrumpleSurface,
  })

  let cardMesh = Scene.mesh(
    buildCrumpleCardMesh({
      cardW: 1.8,
      cardH: 2.8,
      cornerRadius: 0.14,
      ballRadius: metrics.ballVisualR,
      seed: 1,
    }),
  )
  let hasLiveSnapshot = false
  let lastMeshKey = ''

  const solidMeshes: Partial<Record<'light' | 'dark', number>> = {}
  const latticeMeshes: Partial<Record<'light' | 'dark', number>> = {}
  const shadowMats: Partial<Record<'light' | 'dark', number>> = {}
  const shadowMesh = Scene.mesh(buildContactShadowMesh(0.58))

  const getThemeAssets = (isDark: boolean) => {
    const key = isDark ? 'dark' : 'light'
    const solid = (solidMeshes[key] ??= Scene.mesh(buildWastebasketSolidMesh(isDark)))
    const lattice = (latticeMeshes[key] ??= Scene.mesh(buildWastebasketLatticeMesh(isDark)))
    const shadow = (shadowMats[key] ??= Scene.material({
      shading: 'unlit',
      colorTexture: Scene.texture(buildContactShadowTextureData(isDark), {
        colorSpace: 'srgb',
        mipmaps: false,
      }),
      alpha: 'blend',
      depthWrite: false,
      tonemapped: false,
    }))
    return { solid, lattice, shadow }
  }

  const initialAssets = getThemeAssets(dark)
  let solidMesh = initialAssets.solid
  let latticeMesh = initialAssets.lattice
  let shadowMat = initialAssets.shadow

  // Visual wastebasket hierarchy
  const canRoot = world.spawn(
    Scene.Transform({
      position: [metrics.canX, metrics.canBaseY - 2.0, 0],
      scale: [metrics.canScale, metrics.canScale, metrics.canScale],
    }),
    Scene.Hidden(),
  )
  const canSolidEntity = world.spawn(
    Scene.Transform(),
    Scene.Model({ mesh: solidMesh, material: solidMat }),
    World.Parent({ entity: canRoot }),
  )
  const canLatticeEntity = world.spawn(
    Scene.Transform(),
    Scene.Model({ mesh: latticeMesh, material: latticeMat }),
    World.Parent({ entity: canRoot }),
  )
  const canShadowEntity = world.spawn(
    Scene.Transform(),
    Scene.Model({ mesh: shadowMesh, material: shadowMat }),
    Scene.NoShadowCast(),
    Scene.NoShadowReceive(),
    World.Parent({ entity: canRoot }),
  )

  // Keep cardMat referenced at boot so Renderer.create precompiles the custom TypeGPU vertex+surface
  // Metal pipelines during idle warm-up (zero shader stutter on first drag!).
  world.spawn(
    Scene.Transform({ scale: [0, 0, 0] }),
    Scene.Model({ mesh: cardMesh, material: cardMat }),
    Scene.Hidden(),
    Scene.NoShadowCast(),
    Scene.NoShadowReceive(),
    World.Parent({ entity: canRoot }),
  )

  // Static Jolt physics colliders for rim, tapered walls, and interior floor
  const rimColliders: number[] = []
  const wallColliders: number[] = []
  // the screen's sides and top: a thrown ball bounces off them and leaves only through the bottom.
  const edgeColliders: number[] = []
  let floorCollider = 0

  const clearColliders = () => {
    for (const id of rimColliders) world.despawn(id)
    for (const id of wallColliders) world.despawn(id)
    for (const id of edgeColliders) world.despawn(id)
    rimColliders.length = 0
    wallColliders.length = 0
    edgeColliders.length = 0
    if (floorCollider) {
      world.despawn(floorCollider)
      floorCollider = 0
    }
  }

  const rebuildColliders = () => {
    clearColliders()
    const { canX, canBaseY, canScale, canRimY } = metrics
    const topR = CAN_UNIT_TOP_R * canScale
    const botR = CAN_UNIT_BOT_R * canScale
    const h = CAN_UNIT_HEIGHT * canScale
    const rimTube = CAN_UNIT_RIM_TUBE_R * canScale
    const segArcTop = (2 * Math.PI * topR) / COLLIDER_SEGMENTS
    const midR = (topR + botR) * 0.5
    const segArcMid = (2 * Math.PI * midR) / COLLIDER_SEGMENTS
    const wallSlope = Math.atan2(topR - botR, h)
    const wallLen = Math.hypot(h, topR - botR)

    for (let i = 0; i < COLLIDER_SEGMENTS; i++) {
      const phi = (i / COLLIDER_SEGMENTS) * Math.PI * 2
      const cPhi = Math.cos(phi)
      const sPhi = Math.sin(phi)

      const rimEntity = world.spawn(
        Scene.Transform({
          position: [canX + topR * cPhi, canRimY - rimTube * 0.3, topR * sPhi],
          rotation: Scene.turn(-phi, 0, 0),
        }),
        Physics.RigidBody({ type: 'static' }),
        Physics.Collider({
          shape: 'box',
          size: [rimTube * 2.1, rimTube * 2.0, segArcTop * 1.06],
          friction: 0.35,
          restitution: 0.56,
        }),
      )
      rimColliders.push(rimEntity)

      const wallEntity = world.spawn(
        Scene.Transform({
          position: [canX + midR * cPhi, canBaseY + h * 0.5, midR * sPhi],
          rotation: Scene.turn(-phi, 0, -wallSlope),
        }),
        Physics.RigidBody({ type: 'static' }),
        Physics.Collider({
          shape: 'box',
          size: [0.036 * canScale, wallLen * 0.94, segArcMid * 1.12],
          friction: 0.45,
          restitution: 0.36,
        }),
      )
      wallColliders.push(wallEntity)
    }

    floorCollider = world.spawn(
      Scene.Transform({
        position: [canX, canBaseY + CAN_UNIT_FLOOR_Y * canScale, 0],
      }),
      Physics.RigidBody({ type: 'static' }),
      Physics.Collider({
        shape: 'box',
        size: [botR * 1.92, 0.06 * canScale, botR * 1.92],
        friction: 0.72,
        restitution: 0.24,
      }),
    )

    // inner faces sit where the ball's drawn edge meets the screen edge.
    const { worldW, worldH, ballVisualR, ballColliderR } = metrics
    const thick = 1
    const inset = ballVisualR - ballColliderR
    const halfW = worldW * 0.5 - inset + thick * 0.5
    const halfH = worldH * 0.5 - inset + thick * 0.5
    const edges: [[number, number, number], [number, number, number]][] = [
      [[-halfW, 0, 0], [thick, worldH * 4, 8]],
      [[halfW, 0, 0], [thick, worldH * 4, 8]],
      [[0, halfH, 0], [worldW * 2, thick, 8]],
    ]
    for (const [position, size] of edges) {
      edgeColliders.push(
        world.spawn(
          Scene.Transform({ position }),
          Physics.RigidBody({ type: 'static' }),
          Physics.Collider({ shape: 'box', size, friction: 0.3, restitution: 0.55 }),
        ),
      )
    }
  }

  rebuildColliders()

  // Single unified 3D card entity (kinematic while dragging/unfolding -> dynamic Jolt body during flight
  // -> parented child inside canRoot during slide-out so it NEVER pops or cross-fades!)
  let dragCardEntity = 0
  let dynamicBallEntity = 0
  let caughtStaticEntity = 0
  let presentCountdown = 0
  let dragCardStepped = false

  // Simulation state
  let phase: WorldPhase = 'idle'
  let targetSlide = 0
  let slide = 0
  let slideVel = 0
  let armedTarget = 0
  let armedSmooth = 0
  let catchSquash = 0
  let catchSquashVel = 0
  let wobbleX = 0
  let wobbleZ = 0
  let wobbleVelX = 0
  let wobbleVelZ = 0

  // Live 3D card deformation state (interpolated every display frame in Update schedule!)
  let curCrumple = 0
  let targetCrumple = 0
  let curCardScale = 1
  let targetCardScale = 1
  let curBendX = 0
  let curBendY = 0
  let targetBendX = 0
  let targetBendY = 0
  let bendVelX = 0
  let bendVelY = 0
  let cardPosX = 0
  let cardPosY = 0
  let cardTargetPosX = 0
  let cardTargetPosY = 0
  let cardRotX = 0
  let cardRotY = 0
  let cardRotZ = 0
  let cardTargetRotX = 0
  let cardTargetRotY = 0
  let cardTargetRotZ = 0
  let heldSpinX = 0.25
  let heldSpinY = 0.45
  let prevHeldX = 0
  let prevHeldY = 0
  let hasPrevHeld = false

  // Flight & catch state
  let flightElapsed = 0
  let outroTimer = 0
  let hadRimHit = false
  let lastRimHapticAt = -1
  let lastWallHapticAt = -1
  let lastOutcome: 'caught' | 'missed' = 'missed'
  let lastSwish = false

  const despawnDragCard = () => {
    if (dragCardEntity) {
      world.despawn(dragCardEntity)
      dragCardEntity = 0
    }
    hasPrevHeld = false
  }

  const despawnDynamicBall = () => {
    if (dynamicBallEntity) {
      world.despawn(dynamicBallEntity)
      dynamicBallEntity = 0
    }
  }

  const despawnCaughtStatic = () => {
    if (caughtStaticEntity) {
      world.despawn(caughtStaticEntity)
      caughtStaticEntity = 0
    }
  }

  const ensureDragCardEntity = () => {
    if (dragCardEntity) return dragCardEntity
    const q = Scene.turn(cardRotY, cardRotX, cardRotZ)
    dragCardEntity = world.spawn(
      Scene.Transform({
        position: [cardPosX, cardPosY, 0],
        rotation: q,
        scale: [1, 1, 1],
      }),
      Scene.Model({
        mesh: cardMesh,
        material: cardMat,
        custom: [curCrumple, curBendX, curBendY, curCardScale],
      }),
    )
    return dragCardEntity
  }

  const applyCanVisualTransform = () => {
    const visible = slide > 0.008 || targetSlide > 0.008 || phase === 'flying' || phase === 'caughtHold' || phase === 'slidingOut'
    if (visible && world.has(canRoot, Scene.Hidden)) {
      world.remove(canRoot, Scene.Hidden)
    } else if (!visible && !world.has(canRoot, Scene.Hidden)) {
      world.add(canRoot, Scene.Hidden())
    }
    const hiddenDrop = metrics.canScale * 1.45
    const y = metrics.canBaseY - (1 - slide) * hiddenDrop - catchSquash * 0.055 * metrics.canScale
    const armedBoost = 1 + armedSmooth * 0.04
    const sx = metrics.canScale * armedBoost * (1 + catchSquash * 0.095)
    const sy = metrics.canScale * armedBoost * (1 - catchSquash * 0.115)
    const sz = metrics.canScale * armedBoost * (1 + catchSquash * 0.095)
    const pitch = wobbleX + armedSmooth * 0.04
    const roll = wobbleZ - armedSmooth * 0.045
    const t = transformOf(world, canRoot)
    t.position.x = metrics.canX
    t.position.y = y
    t.position.z = 0
    t.scale.x = sx
    t.scale.y = sy
    t.scale.z = sz
    const q = Scene.turn(0, pitch, roll)
    t.rotation.x = q[0]
    t.rotation.y = q[1]
    t.rotation.z = q[2]
    t.rotation.w = q[3]
  }

  const writeDragCardTransform = () => {
    if (!dragCardEntity) return
    const t = transformOf(world, dragCardEntity)
    t.position.x = cardPosX
    t.position.y = cardPosY
    t.position.z = 0
    // blend smoothly from subtle drag card tilt into rolling 3D paper wad spin as crumple -> 1
    const spinBlend = Math.max(0, Math.min(1, (curCrumple - 0.52) / 0.42))
    const rx = cardRotX + (heldSpinX - cardRotX) * spinBlend
    const ry = cardRotY + (heldSpinY - cardRotY) * spinBlend
    const rz = cardRotZ + (0.15 - cardRotZ) * spinBlend
    const q = Scene.turn(ry, rx, rz)
    t.rotation.x = q[0]
    t.rotation.y = q[1]
    t.rotation.z = q[2]
    t.rotation.w = q[3]
    const m = modelOf(world, dragCardEntity)
    m.mesh = cardMesh
    m.custom.set(curCrumple, curBendX, curBendY, curCardScale)
  }

  // Per-display-frame Update system (60Hz / 120Hz ProMotion) for silky-smooth 3D card deformation,
  // elastic paper velocity sway, wastebasket slide/squash/wobble, and zero-stutter unfolding.
  world.systems(
    World.system(
      (w, dt) => {
        if (
          phase === 'idle' &&
          slide === 0 &&
          targetSlide === 0 &&
          slideVel === 0 &&
          catchSquash === 0 &&
          catchSquashVel === 0 &&
          wobbleX === 0 &&
          wobbleVelX === 0 &&
          wobbleZ === 0 &&
          wobbleVelZ === 0 &&
          armedSmooth === armedTarget
        ) {
          return
        }

        const clampedDt = Math.min(dt, 1 / 30)

        // 1) Spring wastebasket slide, armed lift, catch squash, and physical impact wobble
        const slideForce = (targetSlide - slide) * 260 - slideVel * 24
        slideVel += slideForce * clampedDt
        slide = Math.max(0, Math.min(1.12, slide + slideVel * clampedDt))
        if (Math.abs(targetSlide - slide) < 0.002 && Math.abs(slideVel) < 0.01) {
          slide = targetSlide
          slideVel = 0
        }

        armedSmooth += (armedTarget - armedSmooth) * Math.min(1, clampedDt * 14)
        if (Math.abs(armedTarget - armedSmooth) < 0.001) armedSmooth = armedTarget

        const squashForce = -catchSquash * 360 - catchSquashVel * 16
        catchSquashVel += squashForce * clampedDt
        catchSquash += catchSquashVel * clampedDt
        if (Math.abs(catchSquash) < 0.001 && Math.abs(catchSquashVel) < 0.01) {
          catchSquash = 0
          catchSquashVel = 0
        }

        const wForceX = -wobbleX * 220 - wobbleVelX * 11
        const wForceZ = -wobbleZ * 220 - wobbleVelZ * 11
        wobbleVelX += wForceX * clampedDt
        wobbleVelZ += wForceZ * clampedDt
        wobbleX += wobbleVelX * clampedDt
        wobbleZ += wobbleVelZ * clampedDt
        if (Math.abs(wobbleX) < 0.0005 && Math.abs(wobbleVelX) < 0.005) {
          wobbleX = 0
          wobbleVelX = 0
        }
        if (Math.abs(wobbleZ) < 0.0005 && Math.abs(wobbleVelZ) < 0.005) {
          wobbleZ = 0
          wobbleVelZ = 0
        }

        applyCanVisualTransform()

        // 2) Live 120fps 3D card drag deformation / elastic paper sway / smooth cancel unfold
        if (dragCardEntity && (phase === 'dragging' || phase === 'unfolding')) {
          const posAlpha = Math.min(1, clampedDt * 38)
          cardPosX += (cardTargetPosX - cardPosX) * posAlpha
          cardPosY += (cardTargetPosY - cardPosY) * posAlpha
          curCardScale += (targetCardScale - curCardScale) * posAlpha
          cardRotX += (cardTargetRotX - cardRotX) * Math.min(1, clampedDt * 24)
          cardRotY += (cardTargetRotY - cardRotY) * Math.min(1, clampedDt * 24)
          cardRotZ += (cardTargetRotZ - cardRotZ) * Math.min(1, clampedDt * 24)

          // spring-damped elastic paper bend in response to finger movement & velocity
          const bForceX = (targetBendX - curBendX) * 280 - bendVelX * 20
          const bForceY = (targetBendY - curBendY) * 280 - bendVelY * 20
          bendVelX += bForceX * clampedDt
          bendVelY += bForceY * clampedDt
          curBendX = Math3D.clamp(curBendX + bendVelX * clampedDt, -1.6, 1.6)
          curBendY = Math3D.clamp(curBendY + bendVelY * clampedDt, -1.6, 1.6)
          // gently relax velocity bend toward zero if finger pauses
          targetBendX *= Math.exp(-clampedDt * 8)
          targetBendY *= Math.exp(-clampedDt * 8)

          const crumpleRate = phase === 'unfolding' ? 18 : targetCrumple >= 0.99 ? 9.5 : 24
          // hold flat at crumple=0 until Metal has confirmed presenting the opaque 3D card on top of UIKit
          const effectiveTarget = presentCountdown > 0 && phase === 'dragging' ? 0 : targetCrumple
          curCrumple += (effectiveTarget - curCrumple) * Math.min(1, clampedDt * crumpleRate)
          if (Math.abs(effectiveTarget - curCrumple) < 0.002) curCrumple = effectiveTarget

          writeDragCardTransform()
          if (presentCountdown > 0 && phase === 'dragging') dragCardStepped = true

          if (phase === 'unfolding' && curCrumple <= 0.004) {
            curCrumple = 0
            despawnDragCard()
            phase = 'idle'
            onEvent({ type: 'unfolded' })
          }
        }

        // 3) If quick-thrown mid-crumple, finish crushing the 3D card mesh smoothly into a tight wad mid-air
        if (dynamicBallEntity && (phase === 'flying' || phase === 'caughtHold') && curCrumple < 0.999) {
          curCrumple = Math.min(1, curCrumple + clampedDt * 11)
          modelOf(w, dynamicBallEntity).custom.set(curCrumple, 0, 0, curCardScale)
        }

        if (phase === 'missOutro') {
          outroTimer -= clampedDt
          if (outroTimer <= 0) {
            despawnDynamicBall()
            phase = 'idle'
            onEvent({
              type: 'settled',
              outcome: 'missed',
              swish: false,
              hadRimHit,
            })
          }
        } else if (phase === 'slidingOut') {
          outroTimer -= clampedDt
          if (outroTimer <= 0 || slide <= 0.02) {
            despawnCaughtStatic()
            phase = 'idle'
            slide = 0
            slideVel = 0
            applyCanVisualTransform()
            onEvent({
              type: 'settled',
              outcome: lastOutcome,
              swish: lastSwish,
              hadRimHit,
            })
          }
        }

        if (
          phase !== 'idle' ||
          Math.abs(targetSlide - slide) > 0.002 ||
          Math.abs(slideVel) > 0.01 ||
          Math.abs(catchSquash) > 0.001 ||
          Math.abs(wobbleX) > 0.0005 ||
          Math.abs(wobbleZ) > 0.0005
        ) {
          w.requestRender()
        }
      },
      { schedule: World.Schedule.Update },
    ),
    // FixedUpdate system running right after Jolt steps the dynamic ball
    World.system(
      (w, dt) => {
        if (!dynamicBallEntity || (phase !== 'flying' && phase !== 'caughtHold')) return
        const clampedDt = Math.min(dt, 1 / 30)
        flightElapsed += clampedDt

        const rimSet = new Set(rimColliders)
        const wallSet = new Set(wallColliders)
        const edgeSet = new Set(edgeColliders)
        for (const contact of w.read(Physics.Collision)) {
          if (contact.phase !== 'begin') continue
          const other =
            contact.a === dynamicBallEntity
              ? contact.b
              : contact.b === dynamicBallEntity
                ? contact.a
                : 0
          if (!other) continue
          const imp = Math.max(0, contact.impulse)
          const sign = contact.a === dynamicBallEntity ? 1 : -1
          const hitDirX = -contact.normal[0] * sign
          const hitDirZ = -contact.normal[2] * sign
          if (rimSet.has(other)) {
            hadRimHit = true
            const kick = Math.min(2.8, Math.max(0.55, imp * 1.9))
            wobbleVelZ -= hitDirX * kick * 1.45
            wobbleVelX += hitDirZ * kick * 1.15
            if (flightElapsed - lastRimHapticAt > 0.07) {
              lastRimHapticAt = flightElapsed
              onEvent({ type: 'rimHit', impulse: imp })
            }
          } else if (edgeSet.has(other)) {
            if (flightElapsed - lastWallHapticAt > 0.08 && imp > 0.04) {
              lastWallHapticAt = flightElapsed
              onEvent({ type: 'wallHit', impulse: imp, inside: false })
            }
          } else if (wallSet.has(other) || other === floorCollider) {
            const inside = phase === 'caughtHold' || other === floorCollider
            if (!inside) {
              const kick = Math.min(2.2, Math.max(0.4, imp * 1.5))
              wobbleVelZ -= hitDirX * kick
              wobbleVelX += hitDirZ * kick * 0.8
            }
            if (flightElapsed - lastWallHapticAt > 0.08 && imp > 0.04) {
              lastWallHapticAt = flightElapsed
              onEvent({ type: 'wallHit', impulse: imp, inside })
            }
          }
        }

        const bt = transformOf(w, dynamicBallEntity)
        const bx = bt.position.x
        const by = bt.position.y
        const bz = bt.position.z
        const dxCan = bx - metrics.canX
        const distHoriz = Math.hypot(dxCan, bz)

        if (phase === 'flying') {
          const insideMouth =
            distHoriz < metrics.mouthR * 0.92 &&
            by < metrics.canRimY - metrics.ballColliderR * 0.35 &&
            by >= metrics.canBaseY - 0.08
          if (insideMouth) {
            phase = 'caughtHold'
            outroTimer = CATCH_HOLD_SEC
            lastOutcome = 'caught'
            lastSwish = !hadRimHit
            catchSquashVel = 6.2
            wobbleVelZ -= Math.max(-1.2, Math.min(1.2, dxCan * 2.2))
            onEvent({ type: 'caught', swish: lastSwish })
          } else {
            const belowScreen = by < -metrics.worldH * 0.5 - metrics.ballVisualR * 2.6
            if (belowScreen || flightElapsed >= MAX_FLIGHT_SEC) {
              phase = 'missOutro'
              outroTimer = MISS_SETTLE_SEC
              lastOutcome = 'missed'
              lastSwish = false
              targetSlide = 0
              armedTarget = 0
            }
          }
        } else if (phase === 'caughtHold') {
          outroTimer -= clampedDt
          if (outroTimer <= 0) {
            // parent the resting crumpled UI card to canRoot so it rides cleanly inside the
            // wire-mesh wastebasket as the basket slides off-screen (zero disappearance pop!)
            const canT = transformOf(w, canRoot)
            const invScale = 1 / Math.max(0.01, canT.scale.y)
            const localX = (bt.position.x - canT.position.x) * invScale
            const localY = (bt.position.y - canT.position.y) * invScale
            const localZ = (bt.position.z - canT.position.z) * invScale
            const rot: [number, number, number, number] = [
              bt.rotation.x,
              bt.rotation.y,
              bt.rotation.z,
              bt.rotation.w,
            ]
            despawnDynamicBall()
            despawnCaughtStatic()
            caughtStaticEntity = w.spawn(
              Scene.Transform({
                position: [localX, localY, localZ],
                rotation: rot,
                scale: [invScale, invScale, invScale],
              }),
              Scene.Model({
                mesh: cardMesh,
                material: cardMat,
                custom: [1, 0, 0, curCardScale],
              }),
              World.Parent({ entity: canRoot }),
            )
            phase = 'slidingOut'
            targetSlide = 0
            armedTarget = 0
            outroTimer = 0.30
          }
        }
        w.requestRender()
      },
      { after: World.set('physics') },
    ),
  )

  const updateLayout = (nextScreen: Screen, nextInsets: Insets) => {
    if (
      nextScreen.w === screen.w &&
      nextScreen.h === screen.h &&
      nextInsets.left === dockInsets.left &&
      nextInsets.bottom === dockInsets.bottom &&
      nextInsets.safeBottom === dockInsets.safeBottom
    ) {
      return
    }
    screen = nextScreen
    dockInsets = nextInsets
    metrics = computeTrashWorldMetrics(screen, dockInsets)
    rebuildColliders()
    applyCanVisualTransform()
    world.requestRender()
  }

  const setDark = (nextDark: boolean) => {
    if (nextDark === dark) return
    dark = nextDark
    const nextAssets = getThemeAssets(dark)
    solidMesh = nextAssets.solid
    latticeMesh = nextAssets.lattice
    shadowMat = nextAssets.shadow

    world.entity(canSolidEntity).get(Scene.Model).mesh = solidMesh
    world.entity(canLatticeEntity).get(Scene.Model).mesh = latticeMesh
    world.entity(canShadowEntity).get(Scene.Model).material = shadowMat
    Scene.setMaterial(cardMat, { roughness: dark ? 1.0 : 0.0 })

    const sky = skyOf(world, volumeEntity)
    sky.zenith.set(dark ? 0.18 : 0.72, dark ? 0.22 : 0.78, dark ? 0.3 : 0.88)
    sky.horizon.set(dark ? 0.42 : 0.94, dark ? 0.46 : 0.95, dark ? 0.54 : 0.97)
    sky.ground.set(dark ? 0.05 : 0.34, dark ? 0.06 : 0.36, dark ? 0.08 : 0.4)
    world.entity(volumeEntity).get(Scene.Ambient).intensity = dark ? 240 : 420
    world.entity(volumeEntity).get(Scene.EnvironmentLight).intensity = dark ? 0.52 : 0.44
    world.requestRender()
  }

  const setCardSnapshot = (
    image: ImageBitmap,
    rect: PipTrashCardRect,
    cornerRadiusPts: number,
    seed: number,
  ) => {
    const prevTex = liveCardTex
    const prevImage = liveCardImage
    liveCardImage = image
    liveCardTex = Scene.texture(image, { colorSpace: 'srgb', mipmaps: true })
    Scene.setMaterial(cardMat, { colorTexture: liveCardTex })
    if (prevTex) Assets.release(prevTex)
    prevImage?.close()

    const cardW = Math.max(0.1, rect.w / metrics.ptsPerMeter)
    const cardH = Math.max(0.1, rect.h / metrics.ptsPerMeter)
    const cornerRadius = Math.max(0, cornerRadiusPts / metrics.ptsPerMeter)
    const normalizedSeed = Math.max(1, Math.floor(Math.abs(seed)) % 997)
    const meshKey = `${Math.round(rect.w)}x${Math.round(rect.h)}:${Math.round(cornerRadiusPts)}:${normalizedSeed}`
    if (meshKey !== lastMeshKey) {
      const prevMesh = cardMesh
      cardMesh = Scene.mesh(
        buildCrumpleCardMesh({
          cardW,
          cardH,
          cornerRadius,
          ballRadius: metrics.ballVisualR,
          seed: normalizedSeed,
        }),
      )
      lastMeshKey = meshKey
      if (dragCardEntity) modelOf(world, dragCardEntity).mesh = cardMesh
      if (prevMesh) Assets.release(prevMesh)
    }

    hasLiveSnapshot = true
    world.requestRender()
  }

  const updateCardDrag = (state: PipTrashCardDragState) => {
    if (phase === 'flying' || phase === 'caughtHold' || phase === 'missOutro' || phase === 'slidingOut') {
      return
    }
    const clampedPeek = Math.max(0, Math.min(1, state.peek))
    if (state.armed) {
      targetSlide = 1
      armedTarget = 1
    } else if (clampedPeek > 0.005) {
      targetSlide = 0.28 + clampedPeek * 0.68
      armedTarget = clampedPeek * 0.30
    } else {
      targetSlide = 0
      armedTarget = 0
    }

    const [wx, wy] = screenToWorldPoint(state.centerX, state.centerY, screen, metrics)
    if (!dragCardEntity) {
      // snap initial position & flat scale cleanly to exact UIKit card rect (zero frame-0 jump!)
      cardPosX = wx
      cardPosY = wy
      cardTargetPosX = wx
      cardTargetPosY = wy
      curCardScale = state.scale
      targetCardScale = state.scale
      cardRotX = state.rotX
      cardRotY = state.rotY
      cardRotZ = state.rotZ
      cardTargetRotX = state.rotX
      cardTargetRotY = state.rotY
      cardTargetRotZ = state.rotZ
      curCrumple = 0
      targetCrumple = state.crumpleTarget
      curBendX = 0
      curBendY = 0
      bendVelX = 0
      bendVelY = 0
      heldSpinX = 0.28
      heldSpinY = 0.42
      prevHeldX = wx
      prevHeldY = wy
      hasPrevHeld = true
      presentCountdown = 4
      dragCardStepped = false
      ensureDragCardEntity()
      writeDragCardTransform()
    } else {
      cardTargetPosX = wx
      cardTargetPosY = wy
      targetCardScale = state.scale
      cardTargetRotX = state.rotX
      cardTargetRotY = state.rotY
      cardTargetRotZ = state.rotZ
      targetCrumple = Math.max(0, Math.min(1, state.crumpleTarget))
      targetBendX = Math3D.clamp(state.bendX, -1.5, 1.5)
      targetBendY = Math3D.clamp(state.bendY, -1.5, 1.5)
      if (hasPrevHeld && (state.armed || curCrumple > 0.55)) {
        heldSpinY += (wx - prevHeldX) * 2.4
        heldSpinX -= (wy - prevHeldY) * 2.4
      }
      prevHeldX = wx
      prevHeldY = wy
      hasPrevHeld = true
    }

    phase = 'dragging'
    world.requestRender()
  }

  const cancelCardDrag = () => {
    if (phase === 'flying' || phase === 'caughtHold' || phase === 'missOutro' || phase === 'slidingOut') {
      return
    }
    targetSlide = 0
    armedTarget = 0
    targetCrumple = 0
    targetBendX = 0
    targetBendY = 0
    cardTargetRotX = 0
    cardTargetRotY = 0
    cardTargetRotZ = 0
    if (dragCardEntity && curCrumple > 0.02) {
      phase = 'unfolding'
    } else {
      despawnDragCard()
      curCrumple = 0
      phase = 'idle'
      onEvent({ type: 'unfolded' })
    }
    world.requestRender()
  }

  const launchThrow = ({
    startX,
    startY,
    vx,
    vy,
    waitForPresent = false,
  }: {
    startX: number
    startY: number
    vx: number
    vy: number
    waitForPresent?: boolean
  }) => {
    // carry over the EXACT position, rotation, crumple progress, mesh, and live UI texture
    // from dragCardEntity -> dynamicBallEntity on the exact same frame (zero pop, zero swap!)
    let wx: number
    let wy: number
    let startRot: [number, number, number, number]
    if (dragCardEntity) {
      const dt = transformOf(world, dragCardEntity)
      wx = dt.position.x
      wy = dt.position.y
      startRot = [dt.rotation.x, dt.rotation.y, dt.rotation.z, dt.rotation.w]
    } else {
      ;[wx, wy] = screenToWorldPoint(startX, startY, screen, metrics)
      startRot = Scene.turn(heldSpinY, heldSpinX, 0.15)
    }

    despawnDragCard()
    despawnDynamicBall()
    despawnCaughtStatic()

    // the ball leaves the hand with the finger's own velocity: a plain release just drops it.
    const vLinX = Math3D.clamp(vx / metrics.ptsPerMeter, -MAX_THROW_VX, MAX_THROW_VX)
    const vLinY = Math3D.clamp(-vy / metrics.ptsPerMeter, -MAX_THROW_VY, MAX_THROW_VY)

    const spinZ = -Math3D.clamp(vLinX * 2.4, -14, 14)
    const spinX = Math3D.clamp(vLinY * 1.8 + 3.5, -14, 14)
    const spinY = Math3D.clamp(vLinX * 1.4, -10, 10)
    const launchCrumple = Math.max(0.45, Math.min(1, curCrumple))
    curCrumple = launchCrumple

    dynamicBallEntity = world.spawn(
      Scene.Transform({
        position: [wx, wy, 0],
        rotation: startRot,
        scale: [1, 1, 1],
      }),
      Scene.Model({
        mesh: cardMesh,
        material: cardMat,
        custom: [launchCrumple, 0, 0, curCardScale],
      }),
      Physics.RigidBody({ type: 'dynamic', mass: 0.14 }),
      Physics.Collider({
        shape: 'sphere',
        radius: metrics.ballColliderR,
        friction: 0.55,
        restitution: 0.44,
      }),
      Physics.Velocity({
        linear: [vLinX, vLinY, 0],
        angular: [spinX, spinY, spinZ],
      }),
    )

    phase = 'flying'
    presentCountdown = waitForPresent ? 4 : 0
    targetSlide = 1
    armedTarget = 0.25
    flightElapsed = 0
    hadRimHit = false
    lastRimHapticAt = -1
    lastWallHapticAt = -1
    world.requestRender()
  }

  const catchBall = (screenX: number, screenY: number) => {
    if (phase !== 'flying' || !dynamicBallEntity) return false
    const bt = transformOf(world, dynamicBallEntity)
    const [wx, wy] = screenToWorldPoint(screenX, screenY, screen, metrics)
    if (Math.hypot(wx - bt.position.x, wy - bt.position.y) > metrics.ballVisualR * CATCH_REACH) return false
    cardPosX = bt.position.x
    cardPosY = bt.position.y
    despawnDynamicBall()
    curCrumple = 1
    targetCrumple = 1
    presentCountdown = 0
    curBendX = 0
    curBendY = 0
    bendVelX = 0
    bendVelY = 0
    targetBendX = 0
    targetBendY = 0
    ensureDragCardEntity()
    phase = 'dragging'
    moveCaughtBall(screenX, screenY)
    return true
  }

  const moveCaughtBall = (screenX: number, screenY: number) => {
    if (phase !== 'dragging' || !dragCardEntity) return
    const [wx, wy] = screenToWorldPoint(screenX, screenY, screen, metrics)
    if (hasPrevHeld) {
      heldSpinY += (wx - prevHeldX) * 2.4
      heldSpinX -= (wy - prevHeldY) * 2.4
    }
    prevHeldX = wx
    prevHeldY = wy
    hasPrevHeld = true
    cardTargetPosX = wx
    cardTargetPosY = wy
    targetSlide = 1
    armedTarget = 1
    world.requestRender()
  }

  const notifyPresented = () => {
    const ready =
      (phase === 'dragging' && dragCardEntity && dragCardStepped) ||
      (phase === 'flying' && dynamicBallEntity)
    if (presentCountdown > 0 && ready) {
      presentCountdown -= 1
      if (presentCountdown === 0) {
        onEvent({ type: 'cardPresented' })
      }
    }
  }

  const reset = () => {
    presentCountdown = 0
    dragCardStepped = false
    despawnDragCard()
    despawnDynamicBall()
    despawnCaughtStatic()
    phase = 'idle'
    targetSlide = 0
    slide = 0
    slideVel = 0
    armedTarget = 0
    armedSmooth = 0
    catchSquash = 0
    catchSquashVel = 0
    wobbleX = 0
    wobbleZ = 0
    wobbleVelX = 0
    wobbleVelZ = 0
    curCrumple = 0
    targetCrumple = 0
    applyCanVisualTransform()
    world.requestRender()
  }

  const setPaused = (paused: boolean) => {
    world.paused = paused
  }

  const isSimulating = () =>
    phase !== 'idle' ||
    slide > 0.008 ||
    targetSlide > 0.008 ||
    Math.abs(catchSquash) > 0.001 ||
    Math.abs(wobbleX) > 0.001 ||
    Math.abs(wobbleZ) > 0.001

  const dispose = () => {
    despawnDragCard()
    despawnDynamicBall()
    despawnCaughtStatic()
    clearColliders()
    if (liveCardTex) {
      Assets.release(liveCardTex)
      liveCardTex = 0
    }
    liveCardImage?.close()
    liveCardImage = undefined
  }

  return {
    world,
    camera,
    updateLayout,
    setDark,
    setCardSnapshot,
    hasCardSnapshot: () => hasLiveSnapshot,
    updateCardDrag,
    cancelCardDrag,
    launchThrow,
    catchBall,
    moveCaughtBall,
    notifyPresented,
    reset,
    setPaused,
    isSimulating,
    dispose,
  }
}

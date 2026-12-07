// 3D one/game + Jolt physics world for the PiP wastebasket and throwable crumpled paper wad.
// Pure ECS simulation: runs identically on iOS Metal/Jolt and headless in Bun tests.

import { Math3D, Scene, World, type Vec3, type Vec4 } from 'one/game'
import { Physics } from 'one/game/physics'
import type { Insets, Screen } from './floatingCardGeometry'

type WorldInstance = ReturnType<typeof World.create>
type TransformCursor = { position: Vec3; rotation: Vec4; scale: Vec3 }
type SkyCursor = { zenith: Vec3; horizon: Vec3; ground: Vec3 }

function transformOf(world: WorldInstance, id: number): TransformCursor {
  return world.entity(id).get(Scene.Transform) as TransformCursor
}

function skyOf(world: WorldInstance, id: number): SkyCursor {
  return world.entity(id).get(Scene.Sky) as SkyCursor
}
import {
  CAN_UNIT_BOT_R,
  CAN_UNIT_FLOOR_Y,
  CAN_UNIT_HEIGHT,
  CAN_UNIT_RIM_TUBE_R,
  CAN_UNIT_TOP_R,
  buildContactShadowMesh,
  buildContactShadowTextureData,
  buildCrumpledBallMesh,
  buildWastebasketLatticeMesh,
  buildWastebasketSolidMesh,
} from './pipTrashMeshes'
import { TRASH_BALL_SIZE, trashCanRect } from './pipTrashModel'

const CAM_Z = 10
const CAM_FOV = 0.62 // ~35.5 deg vertical FOV: natural top-down peek into bottom-left mouth
const GRAVITY_Y = -18.5
const COLLIDER_SEGMENTS = 12
const FLICK_MIN_SPEED_PTS = 135
const THROW_SPEED_SCALE = 0.64
const MAX_THROW_VX = 9.5
const MAX_THROW_VY = 12.5
const CATCH_HOLD_SEC = 0.56
const MISS_SETTLE_SEC = 0.28
const MAX_FLIGHT_SEC = 2.6

export type PipTrashWorldEvent =
  | { type: 'rimHit'; impulse: number }
  | { type: 'wallHit'; impulse: number; inside: boolean }
  | { type: 'caught'; swish: boolean }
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
  // slightly tighter sphere collider than spiky paper ridges so glancing shots can bank in cleanly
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
  setPull: (peek: number, armed: boolean) => void
  setHeldBall: (screenX: number, screenY: number, scale: number, seed: number) => void
  hideHeldBall: () => void
  launchThrow: (request: {
    startX: number
    startY: number
    vx: number
    vy: number
    seed: number
  }) => void
  reset: () => void
  setPaused: (paused: boolean) => void
  isSimulating: () => boolean
  dispose: () => void
}

type ThrowPhase = 'idle' | 'holding' | 'flying' | 'caughtHold' | 'missOutro' | 'slidingOut'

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

  // Camera cleared to premultiplied transparent so native UI shows cleanly behind the 3D scene
  const camera = world.spawn(
    Scene.Transform(Scene.lookAt([0, 0, CAM_Z], [0, 0, 0])),
    Scene.PerspectiveCamera({ fov: CAM_FOV, near: 0.1, far: 60 }),
    Scene.Camera({ clear: 'color', clearColor: [0, 0, 0, 0] }),
  )

  // Studio environment + lighting calibrated for default EV100 (9.7):
  // Sky feeds metallic IBL reflections without painting the transparent background.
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
    Scene.ShadowBounds({ center: [metrics.canX, metrics.canBaseY + 0.6, 0], radius: 3.5 }),
  )
  world.spawn(
    Scene.Transform({ rotation: Scene.aim([0.68, -0.34, -0.65]) }),
    Scene.DirectionalLight({ color: [0.76, 0.86, 1.0], illuminance: 1050 }),
  )
  world.spawn(
    Scene.Transform({ rotation: Scene.aim([0.15, 0.38, -0.91]) }),
    Scene.DirectionalLight({ color: [0.96, 0.93, 0.90], illuminance: 360 }),
  )

  // Materials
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
  const paperMat = Scene.material({
    metalness: 0.0,
    roughness: 0.93,
    specular: 0.18,
    environmentIntensity: 0.22,
  })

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

  // Cached crumpled paper ball meshes keyed by a small bucket of seeds
  let currentBallSeed = 1
  let currentBallMesh = Scene.mesh(buildCrumpledBallMesh(currentBallSeed, dark))

  const ensureBallMesh = (seed: number) => {
    const normalized = Math.max(1, Math.floor(Math.abs(seed)) % 997)
    if (normalized === currentBallSeed) return currentBallMesh
    currentBallSeed = normalized
    currentBallMesh = Scene.mesh(buildCrumpledBallMesh(currentBallSeed, dark))
    return currentBallMesh
  }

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
  // keep paperMat referenced at boot so Renderer.create precompiles it during idle warm-up
  world.spawn(
    Scene.Transform({ scale: [0, 0, 0] }),
    Scene.Model({ mesh: currentBallMesh, material: paperMat }),
    Scene.Hidden(),
    Scene.NoShadowCast(),
    Scene.NoShadowReceive(),
    World.Parent({ entity: canRoot }),
  )

  // Static Jolt physics colliders for rim, tapered walls, and interior floor
  const rimColliders: number[] = []
  const wallColliders: number[] = []
  let floorCollider = 0

  const clearColliders = () => {
    for (const id of rimColliders) world.despawn(id)
    for (const id of wallColliders) world.despawn(id)
    rimColliders.length = 0
    wallColliders.length = 0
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

      // 1) Rim lip segment: circular ring of thin boxes forming a true bouncy physical lip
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

      // 2) Tapered wall panel matching the basket frustum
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

    // 3) Interior floor catching the ball inside the mesh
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
  }

  rebuildColliders()

  const rimColliderSet = () => new Set(rimColliders)
  const wallColliderSet = () => new Set(wallColliders)

  // Held (kinematic/visual) ball entity + active dynamic physics ball entity
  let heldBallEntity = 0
  let dynamicBallEntity = 0

  // Animation & simulation state
  let phase: ThrowPhase = 'idle'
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
  let heldSpinX = 0.3
  let heldSpinY = 0.5
  let heldScaleSmooth = 0.78
  let heldScaleTarget = 1.0
  let prevHeldX = 0
  let prevHeldY = 0
  let hasPrevHeld = false
  let flightElapsed = 0
  let outroTimer = 0
  let hadRimHit = false
  let lastRimHapticAt = -1
  let lastWallHapticAt = -1
  let lastOutcome: 'caught' | 'missed' = 'missed'
  let lastSwish = false

  const despawnHeldBall = () => {
    if (heldBallEntity) {
      world.despawn(heldBallEntity)
      heldBallEntity = 0
    }
    hasPrevHeld = false
  }

  const despawnDynamicBall = () => {
    if (dynamicBallEntity) {
      world.despawn(dynamicBallEntity)
      dynamicBallEntity = 0
    }
  }

  const applyCanVisualTransform = () => {
    const visible = slide > 0.008 || targetSlide > 0.008 || phase !== 'idle'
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
    // subtle inviting tilt toward center when armed + physical impact wobble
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

  // FixedUpdate system running right after Jolt steps the dynamic ball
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

        // 1) Spring wastebasket slide, armed scale, catch squash, and impact wobble
        const slideForce = (targetSlide - slide) * 260 - slideVel * 24
        slideVel += slideForce * clampedDt
        slide = Math.max(0, Math.min(1.12, slide + slideVel * clampedDt))
        if (Math.abs(targetSlide - slide) < 0.002 && Math.abs(slideVel) < 0.01) {
          slide = targetSlide
          slideVel = 0
        }

        armedSmooth += (armedTarget - armedSmooth) * Math.min(1, clampedDt * 14)
        if (Math.abs(armedTarget - armedSmooth) < 0.001) {
          armedSmooth = armedTarget
        }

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

        if (heldBallEntity && phase === 'holding') {
          heldScaleSmooth += (heldScaleTarget - heldScaleSmooth) * Math.min(1, clampedDt * 24)
          const r = metrics.ballVisualR * heldScaleSmooth
          const ht = transformOf(w, heldBallEntity)
          ht.scale.x = r
          ht.scale.y = r
          ht.scale.z = r
        }

        // 2) Process Jolt collision events during flight / catch hold
        if (dynamicBallEntity && (phase === 'flying' || phase === 'caughtHold')) {
          flightElapsed += clampedDt
          const rimSet = rimColliderSet()
          const wallSet = wallColliderSet()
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
            // direction of force exerted ON the basket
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

          // Check catch / miss geometry on the dynamic ball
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
              const farSideways =
                Math.abs(bx) > metrics.worldW * 0.5 + metrics.ballVisualR * 3.5 &&
                by < metrics.canRimY
              if (belowScreen || farSideways || flightElapsed >= MAX_FLIGHT_SEC) {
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
              // start sliding basket out with ball tucked inside, then settle
              despawnDynamicBall()
              phase = 'slidingOut'
              targetSlide = 0
              armedTarget = 0
              outroTimer = 0.28
            }
          }
        } else if (phase === 'missOutro') {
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
    currentBallMesh = Scene.mesh(buildCrumpledBallMesh(currentBallSeed, dark))

    world.entity(canSolidEntity).get(Scene.Model).mesh = solidMesh
    world.entity(canLatticeEntity).get(Scene.Model).mesh = latticeMesh
    const sm = world.entity(canShadowEntity).get(Scene.Model)
    sm.material = shadowMat
    if (heldBallEntity) world.entity(heldBallEntity).get(Scene.Model).mesh = currentBallMesh
    if (dynamicBallEntity) world.entity(dynamicBallEntity).get(Scene.Model).mesh = currentBallMesh

    const sky = skyOf(world, volumeEntity)
    sky.zenith.set(dark ? 0.18 : 0.72, dark ? 0.22 : 0.78, dark ? 0.3 : 0.88)
    sky.horizon.set(dark ? 0.42 : 0.94, dark ? 0.46 : 0.95, dark ? 0.54 : 0.97)
    sky.ground.set(dark ? 0.05 : 0.34, dark ? 0.06 : 0.36, dark ? 0.08 : 0.4)
    world.entity(volumeEntity).get(Scene.Ambient).intensity = dark ? 240 : 420
    world.entity(volumeEntity).get(Scene.EnvironmentLight).intensity = dark ? 0.52 : 0.44
    world.requestRender()
  }

  const setPull = (peek: number, isArmed: boolean) => {
    if (phase === 'flying' || phase === 'caughtHold' || phase === 'missOutro' || phase === 'slidingOut') {
      return
    }
    const clampedPeek = Math.max(0, Math.min(1, peek))
    if (isArmed) {
      targetSlide = 1
      armedTarget = 1
    } else if (clampedPeek > 0.005) {
      targetSlide = 0.28 + clampedPeek * 0.62
      armedTarget = clampedPeek * 0.25
    } else {
      targetSlide = 0
      armedTarget = 0
    }
    world.requestRender()
  }

  const setHeldBall = (screenX: number, screenY: number, scale: number, seed: number) => {
    if (phase === 'flying' || phase === 'caughtHold' || phase === 'missOutro' || phase === 'slidingOut') {
      return
    }
    phase = 'holding'
    targetSlide = 1
    armedTarget = 1
    const mesh = ensureBallMesh(seed)
    const [wx, wy] = screenToWorldPoint(screenX, screenY, screen, metrics)
    if (hasPrevHeld) {
      heldSpinY += (wx - prevHeldX) * 2.2
      heldSpinX -= (wy - prevHeldY) * 2.2
    }
    prevHeldX = wx
    prevHeldY = wy
    hasPrevHeld = true

    heldScaleTarget = Math.max(0.05, scale)
    if (!heldBallEntity) {
      // start slightly tucked so the 3D wad blooms smoothly into the fading crumpled card
      heldScaleSmooth = Math.min(heldScaleTarget, 0.76)
      const r = metrics.ballVisualR * heldScaleSmooth
      const q = Scene.turn(heldSpinY, heldSpinX, 0.15)
      heldBallEntity = world.spawn(
        Scene.Transform({
          position: [wx, wy, 0],
          rotation: q,
          scale: [r, r, r],
        }),
        Scene.Model({ mesh, material: paperMat }),
      )
    } else {
      const r = metrics.ballVisualR * heldScaleSmooth
      const q = Scene.turn(heldSpinY, heldSpinX, 0.15)
      const t = transformOf(world, heldBallEntity)
      t.position.x = wx
      t.position.y = wy
      t.position.z = 0
      t.scale.x = r
      t.scale.y = r
      t.scale.z = r
      t.rotation.x = q[0]
      t.rotation.y = q[1]
      t.rotation.z = q[2]
      t.rotation.w = q[3]
      world.entity(heldBallEntity).get(Scene.Model).mesh = mesh
    }
    world.requestRender()
  }

  const hideHeldBall = () => {
    despawnHeldBall()
    if (phase === 'holding') {
      phase = 'idle'
      targetSlide = 0
      armedTarget = 0
    }
    world.requestRender()
  }

  const launchThrow = ({
    startX,
    startY,
    vx,
    vy,
    seed,
  }: {
    startX: number
    startY: number
    vx: number
    vy: number
    seed: number
  }) => {
    despawnHeldBall()
    despawnDynamicBall()

    const mesh = ensureBallMesh(seed)
    const [wx, wy] = screenToWorldPoint(startX, startY, screen, metrics)
    const speedPts = Math.hypot(vx, vy)

    let vLinX: number
    let vLinY: number
    if (speedPts < FLICK_MIN_SPEED_PTS) {
      // casual hold-and-release with no flick: gentle natural lob into the wastebasket mouth
      const targetX = metrics.canX
      const targetY = metrics.canRimY + metrics.ballVisualR * 0.45
      const dx = targetX - wx
      const dy = targetY - wy
      const flightT = Math.max(0.46, Math.min(0.76, 0.52 + Math.hypot(dx, dy) * 0.08))
      vLinX = dx / flightT
      vLinY = (dy - 0.5 * GRAVITY_Y * flightT * flightT) / flightT
    } else {
      // genuine user throw driven by real finger velocity — can swish, clink the rim, or miss off-screen!
      vLinX = Math3D.clamp((vx * THROW_SPEED_SCALE) / metrics.ptsPerMeter, -MAX_THROW_VX, MAX_THROW_VX)
      vLinY = Math3D.clamp((-vy * THROW_SPEED_SCALE) / metrics.ptsPerMeter, -MAX_THROW_VY, MAX_THROW_VY)
      // subtle loft assist only when tossing mostly sideways so horizontal tosses still arc nicely
      if (vLinY > -1.2 && vLinY < 2.2) {
        vLinY += 1.15
      }
    }

    const spinZ = -Math3D.clamp(vLinX * 2.4, -14, 14)
    const spinX = Math3D.clamp(vLinY * 1.8 + 3.5, -14, 14)
    const spinY = Math3D.clamp(vLinX * 1.4, -10, 10)
    const q = Scene.turn(heldSpinY, heldSpinX, 0.15)
    const r = metrics.ballVisualR

    dynamicBallEntity = world.spawn(
      Scene.Transform({
        position: [wx, wy, 0],
        rotation: q,
        scale: [r, r, r],
      }),
      Scene.Model({ mesh, material: paperMat }),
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
    targetSlide = 1
    armedTarget = 0.25
    flightElapsed = 0
    hadRimHit = false
    lastRimHapticAt = -1
    lastWallHapticAt = -1
    world.requestRender()
  }

  const reset = () => {
    despawnHeldBall()
    despawnDynamicBall()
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
    despawnHeldBall()
    despawnDynamicBall()
    clearColliders()
  }

  return {
    world,
    camera,
    updateLayout,
    setDark,
    setPull,
    setHeldBall,
    hideHeldBall,
    launchThrow,
    reset,
    setPaused,
    isSimulating,
    dispose,
  }
}

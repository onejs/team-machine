// Real 3D GPU vertex deformation + crisp faceted origami surface lighting for the
// PiP UI card -> crumpled paper wad mesh in one/game (TypeGPU hooks on Scene.material).
//
// Model.custom (arriving as `input.instance` in both hooks):
//   x: crumple progress (0 = pixel-exact flat UI card, 0..0.76 = live drag 3D fold, 1 = tight 3D paper wad)
//   y: dynamic horizontal drag/velocity bend (-1.5..1.5)
//   z: dynamic vertical drag/velocity bend (-1.5..1.5)
//   w: flat card scale matching UIKit pull shrink (~0.82..1.0)
//
// Vertex `input.custom` (from buildCrumpleCardMesh):
//   xyz: target 3D crumpled paper wad position in local world meters
//   w:   signed origami ridge height (-1 = deep crease valley, +1 = sharp ridge)

import tgpu from 'typegpu'
import { Scene } from 'one/game'

export const pipCardCrumpleVertex = /* @__PURE__ */ tgpu.fn(
  [Scene.VertexInput],
  Scene.VertexOutput,
)`(input) {
  let c = clamp(input.instance.x, 0.0, 1.0);
  let bendX = input.instance.y;
  let bendY = input.instance.z;
  let cardScale = max(0.05, input.instance.w);

  let flatPos = vec3f(input.local.xy * cardScale, 0.0);
  let wadPos = input.custom.xyz;
  let ridge = input.custom.w;

  // normalized card coordinates (-1..1) from distortion-free UVs
  let nx = (input.uv.x - 0.5) * 2.0;
  let ny = (0.5 - input.uv.y) * 2.0;
  let rNorm = length(vec2f(nx, ny));
  let edgeCurl = smoothstep(0.18, 1.22, rNorm);

  // stage 1 envelope: kicks in immediately on drag, fades cleanly to 0 at full wad (c == 1)
  let dragEnv = smoothstep(0.0, 0.06, c) * (1.0 - smoothstep(0.68, 1.0, c));
  let flapStrength = smoothstep(0.01, 0.58, c) * (1.0 - smoothstep(0.72, 1.0, c));

  // real 3D hinged diagonal origami corner flaps:
  // each corner rotates around a diagonal crease line in true 3D (hinging inward AND forward in +Z!)
  var folded = flatPos;
  var flipFactor = 0.0;

  // 1) Top-right corner folds diagonally inward & forward toward the camera (strongest early hero fold!)
  let dTR = (nx * 0.72 + ny * 0.69) - 0.44;
  if (dTR > 0.0) {
    let ang = flapStrength * 2.05 * clamp(1.0 + bendX * 0.25, 0.7, 1.35);
    let dist = dTR * 0.62 * cardScale;
    let axis = vec2f(0.72, 0.69);
    folded = vec3f(
      folded.x - axis.x * dist * (1.0 - cos(ang)),
      folded.y - axis.y * dist * (1.0 - cos(ang)),
      folded.z + dist * sin(ang),
    );
    flipFactor = max(flipFactor, smoothstep(1.32, 1.78, ang) * smoothstep(0.02, 0.14, dTR));
  }

  // 2) Bottom-left corner folds inward & forward toward the wastebasket
  let dBL = (-nx * 0.76 - ny * 0.65) - 0.48;
  if (dBL > 0.0) {
    let ang = flapStrength * 1.85 * clamp(1.0 - bendY * 0.22, 0.7, 1.35);
    let dist = dBL * 0.58 * cardScale;
    let axis = vec2f(-0.76, -0.65);
    folded = vec3f(
      folded.x - axis.x * dist * (1.0 - cos(ang)),
      folded.y - axis.y * dist * (1.0 - cos(ang)),
      folded.z + dist * sin(ang),
    );
    flipFactor = max(flipFactor, smoothstep(1.32, 1.78, ang) * smoothstep(0.02, 0.14, dBL));
  }

  // 3) Top-left corner curls inward with asymmetric timing
  let dTL = (-nx * 0.68 + ny * 0.73) - 0.54;
  if (dTL > 0.0) {
    let ang = flapStrength * 1.62;
    let dist = dTL * 0.54 * cardScale;
    let axis = vec2f(-0.68, 0.73);
    folded = vec3f(
      folded.x - axis.x * dist * (1.0 - cos(ang)),
      folded.y - axis.y * dist * (1.0 - cos(ang)),
      folded.z + dist * sin(ang),
    );
    flipFactor = max(flipFactor, smoothstep(1.32, 1.78, ang) * smoothstep(0.02, 0.14, dTL));
  }

  // 4) Bottom-right corner bends backward/inward for genuine 3D opposing paper torsion
  let dBR = (nx * 0.66 - ny * 0.75) - 0.50;
  if (dBR > 0.0) {
    let ang = flapStrength * 1.55;
    let dist = dBR * 0.56 * cardScale;
    let axis = vec2f(0.66, -0.75);
    folded = vec3f(
      folded.x - axis.x * dist * (1.0 - cos(ang)),
      folded.y - axis.y * dist * (1.0 - cos(ang)),
      folded.z + dist * sin(ang) * 0.85,
    );
    flipFactor = max(flipFactor, smoothstep(1.32, 1.78, ang) * smoothstep(0.02, 0.14, dBR));
  }

  // dynamic 1:1 finger drag & velocity wave bends and twists the entire 3D sheet live under the thumb
  let cupZ = edgeCurl * edgeCurl * 0.36 * dragEnv;
  let waveZ = (nx * bendX + ny * bendY) * (0.18 + 0.32 * edgeCurl) * dragEnv;
  let twistZ = (nx * ny) * bendX * 0.28 * dragEnv;
  // crisp geometric origami crease buckling across the live UI card face
  let creaseEnv = smoothstep(0.01, 0.38, c) * (1.0 - smoothstep(0.72, 1.0, c));
  let creaseZ = ridge * 0.28 * creaseEnv;

  // stage 2: progressive corner-first 3D fold arc into the closed crumpled 3D paper wad
  let cornerLead = clamp((rNorm - 0.16) * 0.32, 0.0, 0.30);
  let foldStart = 0.26 - cornerLead * 0.56;
  let foldEnd = 0.99 - cornerLead * 0.28;
  let tRaw = clamp((c - foldStart) / max(0.01, foldEnd - foldStart), 0.0, 1.0);
  let tFold = tRaw * tRaw * (3.0 - 2.0 * tRaw);

  // sweep folding flaps out through 3D +Z with a slight spiral so edges fold OVER each other
  let arcAmp = sin(tFold * 3.14159265);
  let arcZ = arcAmp * (0.18 + 0.40 * edgeCurl) * (0.68 + 0.32 * ridge);
  let swirl = arcAmp * 0.34 * (0.25 + 0.75 * edgeCurl);
  let cs = cos(swirl);
  let sn = sin(swirl);
  let morphed = mix(folded, wadPos, tFold);
  let swirledXY = vec2f(
    morphed.x * cs - morphed.y * sn,
    morphed.x * sn + morphed.y * cs,
  );
  let localPos = vec3f(swirledXY, morphed.z + cupZ + waveZ + twistZ + creaseZ + arcZ);

  let worldPos = (input.transform * vec4f(localPos, 1.0)).xyz;

  // outward sheet normal blended toward closed wad normal
  let curlTilt = vec2f(-nx, -ny) * (edgeCurl * 0.95 * dragEnv + arcAmp * 0.85 * edgeCurl);
  let sheetN = normalize(vec3f(curlTilt.x, curlTilt.y, max(0.15, 1.0 - length(curlTilt) * 0.75)));
  let wadN = normalize(wadPos + vec3f(0.0, 0.0, 0.0001));
  let localN = normalize(mix(sheetN, wadN, tFold));
  let rotMat = mat3x3f(
    input.transform[0].xyz,
    input.transform[1].xyz,
    input.transform[2].xyz,
  );
  let worldN = normalize(rotMat * localN);

  return VertexOutput(
    worldPos,
    worldN,
    vec4f(tFold, flipFactor * (1.0 - tFold), edgeCurl, ridge),
  );
}`.$uses({ VertexOutput: Scene.VertexOutput })

export const pipCardCrumpleSurface = /* @__PURE__ */ tgpu.fn(
  [Scene.SurfaceInput],
  Scene.Surface,
)`(input) {
  let c = clamp(input.instance.x, 0.0, 1.0);
  let tFold = input.custom.x;
  let flapBack = clamp(input.custom.y, 0.0, 1.0);
  let edgeCurl = input.custom.z;
  let ridge = input.custom.w;
  // material.roughness carries theme flag (1 = dark mode, 0 = light mode) without shader recompile
  let dark = clamp(input.roughness, 0.0, 1.0);

  let uiRgb = input.color.rgb;
  // at c == 0, lightMix == 0 -> mix(uiRgb, litRgb, 0) returns unmodified UI pixels (100% pixel-exact!)
  let lightMix = smoothstep(0.0, 0.14, c);

  // exact true 3D flat-shaded triangle normal via screen-space derivatives (in uniform control flow!)
  let rawFace = cross(dpdy(input.world), dpdx(input.world));
  let rawLen = length(rawFace);
  var faceN = select(normalize(input.normal), rawFace / max(rawLen, 0.000001), rawLen > 0.0000001);
  if (dot(faceN, input.view) < 0.0) {
    faceN = -faceN;
  }

  // crisp cardstock paper underside when a hinged corner flap folds past 90 degrees toward camera
  let viewDot = dot(normalize(input.normal), input.view);
  let backMask = clamp(max(flapBack, smoothstep(-0.04, -0.24, viewDot) * (1.0 - smoothstep(0.75, 0.98, tFold))), 0.0, 1.0);
  let paperBack = mix(vec3f(0.80, 0.79, 0.76), vec3f(0.14, 0.16, 0.21), dark);
  // subtle 22% ink bleed-through on the cardstock back like real printed paper
  let backRgb = mix(paperBack, uiRgb * 0.85, 0.22);
  let albedo = mix(uiRgb, backRgb, backMask);

  // 3-point studio lighting aligned with the 3D wire-mesh wastebasket scene
  let keyDir = normalize(vec3f(-0.46, 0.74, 0.49));
  let rimDir = normalize(vec3f(0.70, 0.36, 0.62));
  let fillDir = normalize(vec3f(0.18, -0.40, 0.90));

  let keyNdotL = max(dot(faceN, keyDir), 0.0);
  // high-contrast origami facet shading so angled planes pop dramatically in both dark and light mode
  let keyDiff = clamp(dot(faceN, keyDir) * 0.82 + 0.30, 0.10, 1.24);
  let rimDiff = max(dot(faceN, rimDir), 0.0);
  let fillDiff = max(dot(faceN, fillDir), 0.0);

  let halfKey = normalize(keyDir + input.view);
  let specKey = pow(max(dot(faceN, halfKey), 0.0), 14.0) * (0.18 + max(0.0, ridge) * 0.24);
  let fresnel = pow(1.0 - clamp(dot(faceN, input.view), 0.0, 1.0), 2.4);
  let rimSpec = fresnel * (0.26 + rimDiff * 0.36);

  // hemisphere ambient + deep origami crease-valley AO
  let hemi = mix(
    mix(vec3f(0.28, 0.29, 0.32), vec3f(0.54, 0.57, 0.62), faceN.y * 0.5 + 0.5),
    mix(vec3f(0.26, 0.29, 0.35), vec3f(0.50, 0.56, 0.66), faceN.y * 0.5 + 0.5),
    dark,
  );
  let valleyAO = mix(1.0, clamp(0.50 + 0.50 * smoothstep(-0.85, 0.45, ridge), 0.42, 1.06), smoothstep(0.03, 0.50, c));

  let lightAccum =
    hemi * 0.56 +
    vec3f(1.0, 0.985, 0.96) * keyDiff * 0.70 +
    vec3f(0.76, 0.87, 1.0) * rimDiff * 0.30 +
    vec3f(0.96, 0.93, 0.90) * fillDiff * 0.14;

  // crisp ridge catchlight & paper rim edge so folded dark-mode cards pop off dark backgrounds
  let ridgeLift = mix(0.04, 0.08, dark) * max(0.0, ridge) * smoothstep(0.08, 0.55, c) * (0.35 + 0.65 * keyNdotL);
  let ridgeSheen =
    vec3f(0.94, 0.96, 1.0) *
    (specKey + rimSpec * (0.60 + 0.40 * edgeCurl)) *
    smoothstep(0.03, 0.30, c);
  let litRgb = albedo * lightAccum * valleyAO + ridgeSheen * (0.32 + 0.68 * keyNdotL) + vec3f(ridgeLift);
  let finalRgb = clamp(mix(uiRgb, litRgb, lightMix), vec3f(0.0), vec3f(1.0));

  return Surface(
    vec4f(finalRgb, 1.0),
    faceN,
    0.92,
    0.0,
    vec3f(0.0),
    1.0,
  );
}`.$uses({ Surface: Scene.Surface })

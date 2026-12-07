// Modern High-Res Y2K Sculptural Liquid-Chrome + Glowing Emerald-Glass WGSL shaders (`one/skin`):
//   - High-resolution 3D cyber-organic liquid mercury: pierced negative-space teardrop cutouts,
//     forked razor-sharp curved thorns, razor-contrast obsidian-to-mirror-white studio reflections
//   - Recessed luminous emerald-green glass pods (~1/3 sculpted metal framing ~2/3 crystal-clear glass)
//   - Zero text overlap: sculpted wings hug corners, crowns, and side cheeks cleanly outside content safe zones

const CHROME_ENV_COMMON = `
fn hash21(p: vec2f) -> f32 {
  return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

fn smin(a: f32, b: f32, k: f32) -> f32 {
  let h = max(k - abs(a - b), 0.0) / k;
  return min(a, b) - h * h * k * 0.25;
}

fn smax(a: f32, b: f32, k: f32) -> f32 {
  return -smin(-a, -b, k);
}

fn sdRoundedBox(p: vec2f, b: vec2f, r: f32) -> f32 {
  let cr = min(r, min(b.x, b.y));
  let q = abs(p) - b + vec2f(cr);
  return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - cr;
}

fn sdTopBox(p: vec2f, boxMin: vec2f, boxMax: vec2f, topR: f32, bottomR: f32) -> f32 {
  let c = (boxMin + boxMax) * 0.5;
  let b = (boxMax - boxMin) * 0.5;
  let q0 = p - c;
  let r = select(bottomR, topR, q0.y < 0.0);
  let clampedR = min(r, min(b.x, b.y));
  let q = abs(q0) - b + vec2f(clampedR);
  return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - clampedR;
}

fn sdTaperedSeg(p: vec2f, a: vec2f, b: vec2f, ra: f32, rb: f32) -> f32 {
  let ba = b - a;
  let pa = p - a;
  let h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-5), 0.0, 1.0);
  let r = mix(ra, rb, h * h);
  return length(pa - ba * h) - r;
}

// organic rotated oval/teardrop negative-space piercing punched through liquid-chrome joints
fn sdPiercing(p: vec2f, center: vec2f, radii: vec2f, angle: f32) -> f32 {
  let cs = cos(angle);
  let sn = sin(angle);
  let q = p - center;
  let rot = vec2f(q.x * cs + q.y * sn, -q.x * sn + q.y * cs);
  let k0 = length(rot / max(radii, vec2f(0.5)));
  let k1 = length(rot / max(radii * radii, vec2f(0.25)));
  return k0 * (k0 - 1.0) / max(k1, 1e-4);
}

// high-res organic quadratic-Bezier liquid-chrome blade: swells cleanly through
// the joint (rm) and whips down to a razor-sharp cyber-sigilism point (rb).
fn sdChromeSwoop(
  p: vec2f,
  a: vec2f,
  ctrl: vec2f,
  b: vec2f,
  ra: f32,
  rm: f32,
  rb: f32,
) -> f32 {
  var d = 1e6;
  var prevPt = a;
  var prevR = ra;
  for (var i = 1; i <= 5; i = i + 1) {
    let t = f32(i) / 5.0;
    let it = 1.0 - t;
    let pt = it * it * a + 2.0 * it * t * ctrl + t * t * b;
    let swell = sin(pow(t, 0.78) * 3.14159);
    let baseR = mix(ra, rb, pow(t, 1.5));
    let curR = baseR + max(rm - baseR, 0.0) * swell * 0.86;
    let seg = sdTaperedSeg(p, prevPt, pt, prevR, curR);
    d = min(d, seg);
    prevPt = pt;
    prevR = curR;
  }
  return d;
}

// ultra-sharp modern 3D studio liquid-mercury environment map:
// deep mirror-black reflection valleys snapping instantaneously into blinding
// white studio softbox ribbons + crisp platinum midtones + subtle emerald glass bounce
fn chromeEnv(
  normal: vec3f,
  view: vec3f,
  tiltX: f32,
  tiltY: f32,
  dark: f32,
  greenBounce: f32,
) -> vec3f {
  var r = reflect(view, normal);
  r = normalize(vec3f(
    r.x + r.z * tiltX * 0.95,
    r.y - r.z * tiltY * 0.95,
    r.z
  ));
  let ny = r.y;
  let nx = r.x;

  let wave = sin(nx * 6.4 + r.z * 3.2) * 0.14 + cos(nx * 12.0 - ny * 4.2) * 0.045;
  let h = ny + wave;

  let skySnap = smoothstep(-0.02, 0.07, h);
  let abyssBand = 1.0 - smoothstep(0.0, 0.17, abs(h + 0.055));
  let topRibbon = smoothstep(0.24, 0.34, h) * (1.0 - smoothstep(0.52, 0.64, h));
  let lowerChrome = smoothstep(-0.76, -0.34, h) * (1.0 - smoothstep(-0.24, -0.09, h));
  let sharpGlint = pow(max(1.0 - abs(nx - 0.28 + ny * 0.25), 0.0), 6.0) * smoothstep(-0.25, 0.65, h);
  let counterGlint = pow(max(1.0 - abs(nx + 0.48 - ny * 0.2), 0.0), 5.0) * smoothstep(-0.4, 0.3, h);

  var col = mix(vec3f(0.045, 0.052, 0.062), vec3f(0.87, 0.90, 0.93), skySnap);
  col = mix(col, vec3f(0.012, 0.015, 0.020), abyssBand * mix(0.88, 0.97, dark));
  col += vec3f(1.0, 1.0, 1.0) * topRibbon * mix(0.68, 0.84, dark);
  col += vec3f(0.52, 0.57, 0.63) * lowerChrome * mix(0.55, 0.45, dark);
  col += vec3f(1.0, 1.0, 1.0) * (sharpGlint * 0.86 + counterGlint * 0.46);

  let greenRefl = smoothstep(-0.62, -0.18, h) * (1.0 - smoothstep(-0.04, 0.18, h));
  let bounceTint = mix(vec3f(0.20, 0.72, 0.38), vec3f(0.16, 0.88, 0.38), dark);
  col = mix(col, col * 0.78 + bounceTint * 0.44, greenRefl * greenBounce * mix(0.28, 0.42, dark));

  let fresnel = pow(1.0 - max(dot(normal, -view), 0.0), 2.4);
  col = mix(col, vec3f(0.94, 0.97, 1.0), fresnel * 0.38);

  // dual studio pin-lights + razor Y2K cross-glint sparkle along high-curvature chrome crests
  let l1 = normalize(vec3f(-0.34 + tiltX * 0.65, 0.72 - tiltY * 0.65, 0.58));
  let spec1 = pow(max(dot(normal, normalize(l1 - view)), 0.0), 48.0);
  let l2 = normalize(vec3f(0.58 + tiltX * 0.45, -0.25 - tiltY * 0.45, 0.74));
  let spec2 = pow(max(dot(normal, normalize(l2 - view)), 0.0), 22.0);
  let glintPeak = pow(max(dot(normal, normalize(l1 - view)), 0.0), 140.0);
  col += vec3f(1.0) * (spec1 * 1.15 + glintPeak * 0.95) + vec3f(0.76, 1.0, 0.86) * spec2 * 0.48;

  return clamp(col, vec3f(0.0), vec3f(1.0));
}

// high-relief 3D inflated chrome normal with sharp curved spine & true cylindrical edge roll
fn shadeSculptedChrome(
  dFrame: f32,
  grad: vec2f,
  p: vec2f,
  sizePt: vec2f,
  halfThick: f32,
  tiltX: f32,
  tiltY: f32,
  dark: f32,
  greenBounce: f32,
) -> vec3f {
  let depth = clamp(-dFrame / max(halfThick, 1.2), 0.0, 1.0);
  let edgeT = 1.0 - depth;
  let domeSlope = (edgeT / sqrt(max(1.0 - edgeT * edgeT * 0.72, 0.14))) * 1.15;
  let twist = sin(p.x * 0.062 + p.y * 0.048) * 0.24 + cos(p.x * 0.11 - p.y * 0.085) * 0.12;
  let ridgeMask = smoothstep(0.22, 0.85, depth);
  let nx = grad.x * domeSlope + (-grad.y * twist * ridgeMask * 0.72);
  let ny = -grad.y * domeSlope + (grad.x * twist * ridgeMask * 0.72);
  let nz = sqrt(max(1.0 - min((nx * nx + ny * ny) * 0.36, 0.92), 0.08));
  let normal = normalize(vec3f(nx, ny, nz));
  let view = normalize(vec3f((p.x - sizePt.x * 0.5) / 560.0, (sizePt.y * 0.5 - p.y) / 560.0, -1.0));

  var col = chromeEnv(normal, view, tiltX, tiltY, dark, greenBounce);

  let crest = exp(-pow((depth - 0.62) * 5.2, 2.0)) * 0.32;
  col += vec3f(0.98, 0.99, 1.0) * crest;

  let rimDark = 1.0 - smoothstep(-0.95, 0.0, dFrame);
  let rimCatch = smoothstep(-2.1, -1.15, dFrame) * (1.0 - smoothstep(-1.15, -0.45, dFrame));
  col *= mix(0.10, 1.0, rimDark);
  col += vec3f(0.96, 0.99, 1.0) * rimCatch * 0.34;
  return clamp(col, vec3f(0.0), vec3f(1.0));
}

// sleek modern recessed glowing emerald-green glass (Xbox green-glass pod meets modern iOS glass)
fn shadeGreenGlass(
  p: vec2f,
  boxMin: vec2f,
  boxMax: vec2f,
  dInner: f32,
  dMetal: f32,
  dark: f32,
  tiltX: f32,
  tiltY: f32,
) -> vec3f {
  let span = max(boxMax - boxMin, vec2f(1.0));
  let u = clamp((p.x - boxMin.x) / span.x, 0.0, 1.0);
  let v = clamp((p.y - boxMin.y) / span.y, 0.0, 1.0);

  // Light mode: sleek smoked liquid-jade / frosted emerald glass (refined, crisp, not pastel)
  let lightTop = vec3f(0.84, 0.915, 0.875);
  let lightMid = vec3f(0.67, 0.815, 0.740);
  let lightBot = vec3f(0.73, 0.885, 0.775);

  // Dark mode: deep sleek obsidian-emerald glass with concentrated Xbox-green phosphor lens depth
  let darkTop = vec3f(0.045, 0.135, 0.088);
  let darkMid = vec3f(0.022, 0.072, 0.048);
  let darkBot = vec3f(0.055, 0.215, 0.105);

  let glassLight = mix(mix(lightTop, lightMid, smoothstep(0.0, 0.56, v)), lightBot, smoothstep(0.50, 1.0, v));
  let glassDark = mix(mix(darkTop, darkMid, smoothstep(0.0, 0.54, v)), darkBot, smoothstep(0.46, 1.0, v));
  var col = mix(glassLight, glassDark, dark);

  // concentrated internal emerald-lime caustic lens glow
  let gx = (u - 0.50 - tiltX * 0.14) * 1.35;
  let gy = (v - 0.80 + tiltY * 0.12) * 2.05;
  let caustic = exp(-(gx * gx + gy * gy) * 2.5);
  col += mix(vec3f(0.10, 0.26, 0.12), vec3f(0.14, 0.45, 0.16), dark) * caustic * 0.62;

  // razor-clean curved Y2K glass top specular reflection arc
  let arcY = 0.22 + 0.085 * cos((u - 0.5) * 3.14159) - tiltY * 0.045;
  let inGloss = 1.0 - smoothstep(arcY - 0.018, arcY + 0.018, v);
  let glossGrad = 1.0 - smoothstep(0.0, 0.9, v * 2.2);
  let glossCol = mix(vec3f(0.98, 1.0, 0.99), vec3f(0.48, 0.96, 0.68), dark);
  col = mix(col, glossCol, inGloss * (0.24 + glossGrad * 0.22) * mix(0.78, 0.30, dark));

  // tight mirror specular hairline along top curved glass lip
  let topRim = exp(-v * 32.0) * (1.0 - abs(u - 0.5) * 0.55);
  col += mix(vec3f(0.98, 1.0, 0.99), vec3f(0.58, 1.0, 0.74), dark) * topRim * mix(0.48, 0.34, dark);

  // subtle gyro-reactive diagonal glass reflection band
  let streakCoord = u * 0.78 + v * 0.42 + tiltX * 0.25 - tiltY * 0.20;
  let streak = smoothstep(0.41, 0.47, streakCoord) * (1.0 - smoothstep(0.49, 0.57, streakCoord));
  col += mix(vec3f(0.96, 1.0, 0.98), vec3f(0.45, 0.96, 0.68), dark) * streak * mix(0.14, 0.09, dark);

  // deep recessed contact shadow where the overhanging liquid chrome wraps over the green glass
  let glassAO = 1.0 - smoothstep(-7.5, 0.0, dInner);
  let metalAO = 1.0 - smoothstep(0.0, 12.0, dMetal);
  col *= mix(1.0, mix(0.68, 0.40, dark), clamp((1.0 - glassAO) * 0.48 + metalAO * 0.62, 0.0, 1.0));

  let innerRim = smoothstep(-2.4, -1.2, dInner) * (1.0 - smoothstep(-1.2, -0.35, dInner));
  col += mix(vec3f(0.92, 1.0, 0.95), vec3f(0.30, 0.96, 0.52), dark) * innerRim * mix(0.35, 0.46, dark);

  return clamp(col, vec3f(0.0), vec3f(1.0));
}
`

// ── 1. Sleek Modern Liquid-Silver (light) / Deep Obsidian-Emerald Studio Void (dark) ──
export const CHROME_GROUND_WGSL = `
fn hash21(p: vec2f) -> f32 {
  return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

fn shade(uv: vec2f) -> vec4f {
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let lightTop = vec3f(0.865, 0.892, 0.886);
  let lightBot = vec3f(0.775, 0.818, 0.808);
  let darkTop = vec3f(0.024, 0.035, 0.033);
  let darkBot = vec3f(0.012, 0.020, 0.018);
  var rgb = mix(mix(lightTop, lightBot, uv.y), mix(darkTop, darkBot, uv.y), dark);

  let d = length((uv - vec2f(0.22, 0.12)) * vec2f(1.0, 1.3));
  let sheen = (1.0 - smoothstep(0.0, 1.0, d)) * mix(0.075, 0.045, dark);
  let glowD = length((uv - vec2f(0.55, 0.58)) * vec2f(1.05, 0.95));
  let emeraldGlow = (1.0 - smoothstep(0.0, 0.9, glowD)) * mix(0.04, 0.075, dark);
  rgb += vec3f(sheen) + vec3f(0.14, 0.88, 0.42) * emeraldGlow * mix(0.22, 0.52, dark);

  let px = floor(uv * uniforms.resolution);
  let grain = (hash21(px) - 0.5) * mix(0.010, 0.009, dark);
  rgb += vec3f(grain);
  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), 1.0);
}
`

// ── 2. Modern Cyber-Chrome Sculpted Top HUD (~1/3 Pierced Liquid Metal + ~2/3 Glowing Green Glass) ──
export const CHROME_HUD_TOP_WGSL = `
${CHROME_ENV_COMMON}

fn sdChromeHudMass(p: vec2f, boxMin: vec2f, boxMax: vec2f, topR: f32, bottomR: f32) -> f32 {
  let w = boxMax.x - boxMin.x;
  let h = boxMax.y - boxMin.y;
  let dOuter = sdTopBox(p, boxMin, boxMax, topR, bottomR);
  let dInner = sdTopBox(
    p,
    boxMin + vec2f(5.0, 4.2),
    boxMax - vec2f(5.0, 4.8),
    max(topR - 5.0, 8.0),
    max(bottomR - 4.0, 6.0)
  );
  var dMass = max(dOuter, -dInner);

  // SYMMETRIC SLEEK CYBER-CHROME LOWER-CHEEK WINGS: starts cleanly below the iOS status bar
  // clock (safeTop = 44pt on tall notch HUDs) with smooth, balanced mirrored curves (no lumpy spike!)
  let safeTop = select(0.0, 44.0, h > 88.0);
  let yWingTop = boxMin.y + safeTop;
  let leftMain = sdChromeSwoop(
    p,
    vec2f(boxMin.x + 5.0, yWingTop + 8.0),
    vec2f(boxMin.x + 10.0, boxMax.y - 8.0),
    vec2f(boxMin.x + w * 0.30, boxMax.y - 2.5),
    1.2, 14.0, 0.45
  );
  let leftFork = sdChromeSwoop(
    p,
    vec2f(boxMin.x + 16.0, boxMax.y - 11.0),
    vec2f(boxMin.x + w * 0.16, boxMax.y - 19.0),
    vec2f(boxMin.x + w * 0.30, boxMax.y - 6.0),
    5.0, 3.8, 0.35
  );

  // mirrored sleek right cheek wing
  let rightWing = sdChromeSwoop(
    p,
    vec2f(boxMax.x - w * 0.30, boxMax.y - 2.5),
    vec2f(boxMax.x - 10.0, boxMax.y - 8.0),
    vec2f(boxMax.x - 5.0, yWingTop + 8.0),
    0.45, 14.0, 1.2
  );
  let rightFork = sdChromeSwoop(
    p,
    vec2f(boxMax.x - 16.0, boxMax.y - 11.0),
    vec2f(boxMax.x - w * 0.16, boxMax.y - 19.0),
    vec2f(boxMax.x - w * 0.30, boxMax.y - 6.0),
    5.0, 3.8, 0.35
  );

  dMass = smin(dMass, leftMain, 6.0);
  dMass = smin(dMass, leftFork, 3.6);
  dMass = smin(dMass, rightWing, 6.0);
  dMass = smin(dMass, rightFork, 3.6);

  // balanced teardrop piercings carved cleanly inside the lower-left & lower-right cheeks
  let holeL = sdPiercing(p, vec2f(boxMin.x + 16.5, boxMax.y - 15.0), vec2f(5.2, 2.7), 0.50);
  let holeR = sdPiercing(p, vec2f(boxMax.x - 16.5, boxMax.y - 15.0), vec2f(5.2, 2.7), -0.50);
  dMass = smax(dMass, -holeL, 1.4);
  dMass = smax(dMass, -holeR, 1.4);

  return smax(dMass, dOuter - 1.5, 3.5);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let edgeGap = max(uniforms.edgeGap, 4.0);
  let lipBelow = max(uniforms.lipBelow, 2.0);
  let boxMin = vec2f(edgeGap, edgeGap);
  let boxMax = vec2f(sizePt.x - edgeGap, sizePt.y - lipBelow);
  let topR = uniforms.topRadius;
  let bottomR = max(uniforms.bottomRadius, 14.0);

  let innerMin = boxMin + vec2f(4.5, 4.0);
  let innerMax = boxMax - vec2f(4.5, 4.5);
  let dInner = sdTopBox(p, innerMin, innerMax, max(topR - 4.5, 8.0), max(bottomR - 4.0, 6.0));
  // fast-path: pure interior glass far from lower-cheek chrome wings skips Bezier SDFs
  if (dInner < -26.0 && p.x > boxMin.x + 42.0 && p.x < boxMax.x - 42.0) {
    return vec4f(shadeGreenGlass(p, innerMin, innerMax, dInner, 99.0, dark, 0.0, 0.0), 1.0);
  }
  let dMass = sdChromeHudMass(p, boxMin, boxMax, topR, bottomR);

  let inInner = clamp(0.5 - dInner, 0.0, 1.0);
  let inMass = clamp(0.5 - dMass, 0.0, 1.0);
  let shadowMask = (1.0 - smoothstep(-1.0, 6.5, dMass - 1.4)) * (1.0 - inMass) * (1.0 - inInner);

  if (inInner <= 0.001 && inMass <= 0.001 && shadowMask <= 0.001) {
    return vec4f(0.0);
  }

  var rgb = vec3f(0.0);
  var alpha = 0.0;

  if (inInner > 0.001) {
    var glass = shadeGreenGlass(p, innerMin, innerMax, dInner, dMass, dark, 0.0, 0.0);
    let eqOrigin = vec2f(innerMax.x - 46.0, innerMax.y - 12.0);
    let eqRel = p - eqOrigin;
    if (eqRel.x >= 0.0 && eqRel.x < 22.0 && eqRel.y >= -12.0 && eqRel.y <= 0.0) {
      let barIdx = floor(eqRel.x / 4.4);
      let inBarX = fract(eqRel.x / 4.4) < 0.62;
      var barH = 5.0;
      if (barIdx == 0.0) { barH = 6.0; }
      else if (barIdx == 1.0) { barH = 11.0; }
      else if (barIdx == 2.0) { barH = 7.5; }
      else if (barIdx == 3.0) { barH = 9.5; }
      else { barH = 4.5; }
      if (inBarX && -eqRel.y <= barH) {
        let eqCol = mix(vec3f(0.06, 0.44, 0.14), vec3f(0.56, 1.0, 0.24), dark);
        glass = mix(glass, eqCol, 0.88);
      }
    }
    rgb = glass;
    alpha = inInner;
  }

  if (inMass > 0.001) {
    let e = vec2f(0.45, 0.0);
    let grad = normalize(vec2f(
      sdChromeHudMass(p + e.xy, boxMin, boxMax, topR, bottomR) - sdChromeHudMass(p - e.xy, boxMin, boxMax, topR, bottomR),
      sdChromeHudMass(p + e.yx, boxMin, boxMax, topR, bottomR) - sdChromeHudMass(p - e.yx, boxMin, boxMax, topR, bottomR)
    ) + vec2f(1e-5, 0.0));
    let chrome = shadeSculptedChrome(dMass, grad, p, sizePt, 9.0, 0.0, 0.0, dark, 0.80);
    rgb = mix(rgb, chrome, inMass);
    alpha = max(alpha, inMass);
  }

  if (shadowMask > 0.001 && alpha < 0.99) {
    let sa = shadowMask * mix(0.32, 0.65, dark);
    rgb = mix(vec3f(0.01, 0.03, 0.02), rgb, alpha);
    alpha = max(alpha, sa);
  }

  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), clamp(alpha, 0.0, 1.0));
}
`

// ── 3. Gyro-Reactive Liquid-Chrome Specular Gleam Over Header Readout ─────────
export const CHROME_HUD_COVER_WGSL = `
${CHROME_ENV_COMMON}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let edgeGap = max(uniforms.edgeGap, 4.0);
  let lipBelow = max(uniforms.lipBelow, 2.0);
  let boxMin = vec2f(edgeGap, edgeGap);
  let boxMax = vec2f(sizePt.x - edgeGap, sizePt.y - lipBelow);
  let topR = uniforms.topRadius;
  let bottomR = max(uniforms.bottomRadius, 14.0);

  let dOuter = sdTopBox(p, boxMin, boxMax, topR, bottomR);
  let inside = clamp(0.5 - dOuter, 0.0, 1.0);
  if (inside <= 0.001) {
    return vec4f(0.0);
  }

  // intense gyro-reactive mirror glint ribbon + razor twin highlight sweeping across the HUD
  let bandCoord = (uv.x * 0.85 + uv.y * 0.50) + uniforms.tiltX * 0.42 - uniforms.tiltY * 0.32;
  let wideSheen = smoothstep(0.30, 0.43, bandCoord) * (1.0 - smoothstep(0.45, 0.60, bandCoord));
  let razorGlint = exp(-pow((bandCoord - 0.44) * 32.0, 2.0));
  let rimSheen = smoothstep(-9.0, -1.2, dOuter) * (0.28 + razorGlint * 0.55);
  let outA = clamp((wideSheen * mix(0.20, 0.16, dark) + razorGlint * mix(0.42, 0.38, dark) + rimSheen) * inside, 0.0, 0.68);
  let rgb = mix(vec3f(0.95, 1.0, 0.98), vec3f(0.76, 1.0, 0.88), dark * (1.0 - razorGlint * 0.85));
  return vec4f(rgb, outA);
}
`

// ── 4. Sculpted Cyber-Chrome Forked Hanging Blades + Underside Roll-off ───────
export const CHROME_ROLLOFF_WGSL = `
${CHROME_ENV_COMMON}

fn sdChromeTendrils(p: vec2f, sizePt: vec2f, lcdHeight: f32, edgeGap: f32) -> f32 {
  let y0 = lcdHeight - 3.0;
  let lx = edgeGap + 2.0;
  let rx = sizePt.x - edgeGap - 2.0;

  // sleeker side-hugging corner fangs (stay cleanly in the outer 16pt margins, never covering chat text!)
  let lMain = sdChromeSwoop(p, vec2f(lx + 24.0, y0 - 3.0), vec2f(lx + 4.5, y0 + 5.0), vec2f(lx + 1.0, y0 + 40.0), 5.2, 8.8, 0.35);
  let lFork = sdChromeSwoop(p, vec2f(lx + 9.0, y0 + 2.0), vec2f(lx + 16.0, y0 + 13.0), vec2f(lx + 8.0, y0 + 26.0), 4.2, 3.2, 0.35);
  let dLeft = smin(lMain, lFork, 3.6);

  let rMain = sdChromeSwoop(p, vec2f(rx - 24.0, y0 - 3.0), vec2f(rx - 4.5, y0 + 5.0), vec2f(rx - 1.0, y0 + 36.0), 5.0, 8.2, 0.35);
  let rFork = sdChromeSwoop(p, vec2f(rx - 9.0, y0 + 2.0), vec2f(rx - 15.0, y0 + 12.0), vec2f(rx - 7.5, y0 + 24.0), 4.0, 3.0, 0.35);
  let dRight = smin(rMain, rFork, 3.6);
  return min(dLeft, dRight);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let edgeGap = max(uniforms.edgeGap, 4.0);
  let lcdHeight = uniforms.lcdHeight;
  let rollHeight = max(uniforms.rollHeight, 14.0);

  let dTendril = sdChromeTendrils(p, sizePt, lcdHeight, edgeGap);
  let inTendril = clamp(0.5 - dTendril, 0.0, 1.0);
  if (inTendril > 0.001) {
    let e = vec2f(0.45, 0.0);
    let grad = normalize(vec2f(
      sdChromeTendrils(p + e.xy, sizePt, lcdHeight, edgeGap) - sdChromeTendrils(p - e.xy, sizePt, lcdHeight, edgeGap),
      sdChromeTendrils(p + e.yx, sizePt, lcdHeight, edgeGap) - sdChromeTendrils(p - e.yx, sizePt, lcdHeight, edgeGap)
    ) + vec2f(1e-5, 0.0));
    let col = shadeSculptedChrome(dTendril, grad, p, sizePt, 7.0, 0.0, 0.0, dark, 0.78);
    return vec4f(col, inTendril);
  }

  let dy = p.y - lcdHeight;
  if (dy < 0.0 || dy > rollHeight) {
    return vec4f(0.0);
  }
  let u = clamp(1.0 - dy / rollHeight, 0.0, 1.0);
  let shadowAlpha = pow(u, 2.2) * mix(0.26, 0.56, dark);
  let backdrop = sample_backdrop(uv);
  let shaded = backdrop.rgb * (1.0 - shadowAlpha);
  return vec4f(shaded, smoothstep(0.0, 0.35, u));
}
`

// ── 5. Sculptural Cyber-Chrome Composer Chassis (sweeps top-right & bottom-left, text & Send 100% clear!) ──
export const CHROME_COMPOSER_WGSL = `
${CHROME_ENV_COMMON}

fn sdComposerMass(p: vec2f, sizePt: vec2f) -> f32 {
  let w = sizePt.x;
  let h = sizePt.y;
  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(2.0, 2.0);
  let dOuter = sdRoundedBox(p - c, b, 20.0);
  let dInner = sdRoundedBox(p - c, b - vec2f(4.0, 3.6), 16.0);
  var dMass = max(dOuter, -dInner);

  // TOP-RIGHT SCULPTED CHROME BROW (hugs top edge & upper-right curve, clear of placeholder text & Send!)
  let topRightBrow = sdChromeSwoop(p, vec2f(w * 0.44, 3.0), vec2f(w * 0.94, 0.0), vec2f(w - 4.0, h * 0.42), 0.40, 9.5, 0.42);
  let topRightFork = sdChromeSwoop(p, vec2f(w - 14.0, 6.5), vec2f(w * 0.78, 12.0), vec2f(w * 0.56, 4.0), 4.6, 3.2, 0.35);
  var dTR = smin(topRightBrow, topRightFork, 3.8);
  dTR = smax(dTR, -sdPiercing(p, vec2f(w - 20.0, 6.8), vec2f(4.8, 1.9), 0.16), 1.1);

  // BOTTOM-LEFT SCULPTED CHROME CRADLE (sweeps strictly below + MIC along the bottom rim!)
  let botLeftCradle = sdChromeSwoop(p, vec2f(4.0, h - 18.0), vec2f(14.0, h + 2.0), vec2f(w * 0.56, h - 3.0), 0.42, 8.2, 0.38);
  let botLeftFork = sdChromeSwoop(p, vec2f(w * 0.18, h - 5.5), vec2f(w * 0.32, h - 9.5), vec2f(w * 0.48, h - 4.0), 4.2, 3.0, 0.35);
  var dBL = smin(botLeftCradle, botLeftFork, 3.6);
  dBL = smax(dBL, -sdPiercing(p, vec2f(w * 0.24, h - 5.8), vec2f(4.6, 1.8), -0.10), 1.1);

  // tight outer corner hooks on top-left & bottom-right (stays strictly in the outer bezel!)
  let tlHook = sdChromeSwoop(p, vec2f(3.8, 22.0), vec2f(1.5, 1.5), vec2f(28.0, 3.0), 0.35, 5.2, 0.35);
  let brHook = sdChromeSwoop(p, vec2f(w - 26.0, h - 3.0), vec2f(w - 1.5, h - 1.5), vec2f(w - 3.8, h - 22.0), 0.35, 5.2, 0.35);

  dMass = smin(dMass, dTR, 5.5);
  dMass = smin(dMass, dBL, 5.5);
  dMass = smin(dMass, tlHook, 4.0);
  dMass = smin(dMass, brHook, 4.0);

  return smax(dMass, dOuter - 1.0, 3.5);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);

  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(2.5, 2.5);
  let innerMin = vec2f(6.0, 5.5);
  let innerMax = sizePt - vec2f(6.0, 5.5);
  let dInner = sdRoundedBox(p - c, b - vec2f(3.8, 3.4), 16.0);
  if (dInner < -16.0) {
    return vec4f(shadeGreenGlass(p, innerMin, innerMax, dInner, 99.0, dark, uniforms.tiltX, uniforms.tiltY), 1.0);
  }
  let dMass = sdComposerMass(p, sizePt);

  let inInner = clamp(0.5 - dInner, 0.0, 1.0);
  let inMass = clamp(0.5 - dMass, 0.0, 1.0);
  let dropShadow = (1.0 - smoothstep(-0.5, 6.5, dMass - 1.2)) * (1.0 - inMass) * (1.0 - inInner);

  if (inInner <= 0.001 && inMass <= 0.001 && dropShadow <= 0.001) {
    return vec4f(0.0);
  }

  var rgb = vec3f(0.0);
  var alpha = 0.0;

  if (inInner > 0.001) {
    rgb = shadeGreenGlass(p, innerMin, innerMax, dInner, dMass, dark, uniforms.tiltX, uniforms.tiltY);
    alpha = inInner;
  }

  if (inMass > 0.001) {
    let e = vec2f(0.45, 0.0);
    let grad = normalize(vec2f(
      sdComposerMass(p + e.xy, sizePt) - sdComposerMass(p - e.xy, sizePt),
      sdComposerMass(p + e.yx, sizePt) - sdComposerMass(p - e.yx, sizePt)
    ) + vec2f(1e-5, 0.0));
    let chrome = shadeSculptedChrome(dMass, grad, p, sizePt, 8.5, uniforms.tiltX, uniforms.tiltY, dark, 0.85);
    rgb = mix(rgb, chrome, inMass);
    alpha = max(alpha, inMass);
  }

  if (dropShadow > 0.001 && alpha < 0.99) {
    let sa = dropShadow * mix(0.32, 0.68, dark);
    rgb = mix(vec3f(0.01, 0.03, 0.02), rgb, alpha);
    alpha = max(alpha, sa);
  }

  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), clamp(alpha, 0.0, 1.0));
}
`

// ── 6. Y2K Beveled Chrome Capsule Keys + Glossy Acid-Lime Aqua Gel Send Pill ──
export const CHROME_KEYCAP_WGSL = `
${CHROME_ENV_COMMON}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let press = clamp(uniforms.press, 0.0, 1.0);
  let ready = clamp(uniforms.ready, 0.0, 1.0);
  let tx = clamp(uniforms.tiltX, -1.0, 1.0);
  let ty = clamp(uniforms.tiltY, -1.0, 1.0);

  let halfW = sizePt.x * 0.5 - 1.2;
  let halfH = sizePt.y * 0.5 - 1.2;
  let pillR = min(halfH, 11.0);
  let travelY = mix(-0.7, 1.2, press);
  let center = vec2f(sizePt.x * 0.5, sizePt.y * 0.5 + travelY);

  let dBody = sdRoundedBox(p - center, vec2f(halfW, halfH - 0.6), pillR);
  let inBody = clamp(0.5 - dBody, 0.0, 1.0);

  let shadowCenter = vec2f(sizePt.x * 0.5, sizePt.y * 0.5 + 1.9 - press * 1.1);
  let dShadow = sdRoundedBox(p - shadowCenter, vec2f(halfW + 0.3, halfH - 0.5), pillR);
  let inShadow = clamp(0.5 - dShadow, 0.0, 1.0) * (1.0 - inBody);

  if (inBody <= 0.001 && inShadow <= 0.001) {
    return vec4f(0.0);
  }

  var rgb = vec3f(0.0);
  var alpha = 0.0;

  if (inShadow > 0.001) {
    rgb = mix(vec3f(0.05, 0.14, 0.09), vec3f(0.01, 0.03, 0.02), dark);
    alpha = inShadow * mix(0.68, 0.88, dark);
  }

  if (inBody > 0.001) {
    let localY = clamp((p.y - (center.y - halfH)) / max(halfH * 2.0, 1.0), 0.0, 1.0);
    let localX = clamp((p.x - (center.x - halfW)) / max(halfW * 2.0, 1.0), 0.0, 1.0);

    let nx = (localX - 0.5) * 1.28 + tx * 0.35;
    let ny = (0.5 - localY) * 1.48 - ty * 0.35;
    let normal = normalize(vec3f(nx, ny, 1.0));
    let view = vec3f(0.0, 0.0, -1.0);

    let dGloss = sdRoundedBox(
      p - vec2f(center.x, center.y - halfH * 0.34),
      vec2f(halfW - 2.8, halfH * 0.38),
      max(pillR - 2.2, 3.0)
    );
    let glossMask = clamp(0.5 - dGloss, 0.0, 1.0) * (1.0 - smoothstep(0.0, 0.55, localY));

    let chromeCol = chromeEnv(normal, view, tx * 0.55, ty * 0.55, dark, 0.72);
    let brushedBase = mix(
      mix(vec3f(0.94, 0.96, 0.96), vec3f(0.60, 0.66, 0.68), localY),
      mix(vec3f(0.22, 0.27, 0.30), vec3f(0.07, 0.09, 0.11), localY),
      dark
    );
    var metalKey = mix(brushedBase, chromeCol, mix(0.62, 0.70, dark));
    metalKey += vec3f(1.0) * glossMask * mix(0.50, 0.34, dark);

    let limeTop = vec3f(0.70, 1.0, 0.32);
    let limeMid = vec3f(0.36, 0.90, 0.14);
    let limeBot = vec3f(0.14, 0.58, 0.05);
    var limeKey = mix(mix(limeTop, limeMid, smoothstep(0.0, 0.55, localY)), limeBot, smoothstep(0.48, 1.0, localY));
    let gelBounce = smoothstep(0.52, 0.96, localY) * (1.0 - smoothstep(0.92, 1.0, localY)) * (1.0 - abs(localX - 0.5) * 1.3);
    limeKey += vec3f(0.54, 0.88, 0.24) * max(gelBounce, 0.0) * 0.72;
    limeKey = mix(limeKey, vec3f(0.98, 1.0, 0.93), glossMask * 0.80);

    var keyRgb = mix(metalKey, limeKey, ready);
    keyRgb *= 1.0 - press * 0.14;

    let outerRim = 1.0 - smoothstep(-1.1, 0.0, dBody);
    let innerRim = smoothstep(-2.3, -1.2, dBody) * (1.0 - smoothstep(-1.2, -0.45, dBody));
    let rimDark = mix(vec3f(0.08, 0.12, 0.11), vec3f(0.01, 0.02, 0.02), dark);
    keyRgb = mix(rimDark, keyRgb, outerRim);
    keyRgb += vec3f(0.96, 1.0, 0.98) * innerRim * mix(0.42, 0.30, dark);

    rgb = mix(rgb, keyRgb, inBody);
    alpha = max(alpha, inBody);
  }

  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), clamp(alpha, 0.0, 1.0));
}
`

// ── 7. Full-Screen High-Res Cyber-Sigilism Liquid-Chrome Perimeter Armor ──────
// Follows the actual 55pt iPhone corner curvature cleanly — NEVER cuts across 9:41, 5G, or bottom dock labels!
export const CHROME_DISPLAY_FRAME_WGSL = `
${CHROME_ENV_COMMON}

fn sdDisplayBezel(p: vec2f, sizePt: vec2f, cornerR: f32) -> f32 {
  let w = sizePt.x;
  let h = sizePt.y;
  let c = sizePt * 0.5;
  let bOuter = sizePt * 0.5 - vec2f(0.5, 0.5);
  let rOuter = clamp(max(cornerR - 0.5, 0.0), 0.0, min(bOuter.x, bOuter.y));
  let dOuter = sdRoundedBox(p - c, bOuter, rOuter);
  let tubeW = 2.4;
  let dInner = sdRoundedBox(p - c, bOuter - vec2f(tubeW, tubeW), max(rOuter - tubeW, 0.0));
  var dFrame = max(dOuter, -dInner);

  // true Bezier tangent control points outside the 55pt corner so the chrome arc
  // hugs the physical screen glass tightly — 100% clear of 9:41, 5G, CHATS, and CODE!
  let rArc = max(rOuter, 18.0);
  let kDiag = rArc * 0.293;

  // TOP-LEFT & TOP-RIGHT CURVED CHROME BROWS
  let tlArc = sdChromeSwoop(p, vec2f(3.0, rArc + 32.0), vec2f(-12.0, -12.0), vec2f(rArc + 30.0, 3.0), 0.38, 9.2, 0.38);
  let tlSideFin = sdChromeSwoop(p, vec2f(4.5, rArc + 6.0), vec2f(11.5, rArc + 38.0), vec2f(3.2, rArc + 86.0), 4.8, 3.4, 0.35);
  var dTL = smin(tlArc, tlSideFin, 4.0);
  dTL = smax(dTL, -sdPiercing(p, vec2f(6.5, rArc + 16.0), vec2f(2.1, 5.2), -0.16), 1.0);

  let trArc = sdChromeSwoop(p, vec2f(w - rArc - 30.0, 3.0), vec2f(w + 12.0, -12.0), vec2f(w - 3.0, rArc + 32.0), 0.38, 9.2, 0.38);
  let trSideFin = sdChromeSwoop(p, vec2f(w - 4.5, rArc + 6.0), vec2f(w - 11.5, rArc + 38.0), vec2f(w - 3.2, rArc + 86.0), 4.8, 3.4, 0.35);
  var dTR = smin(trArc, trSideFin, 4.0);
  dTR = smax(dTR, -sdPiercing(p, vec2f(w - 6.5, rArc + 16.0), vec2f(2.1, 5.2), 0.16), 1.0);

  // BOTTOM-LEFT & BOTTOM-RIGHT SCULPTED CYBER-ORGANIC WING CRADLES
  // Hugs the physical bottom screen arc cleanly below & outside the floating tab dock!
  let blArc = sdChromeSwoop(p, vec2f(3.0, h - rArc - 62.0), vec2f(-18.0, h + 18.0), vec2f(rArc + 64.0, h - 3.0), 0.40, 12.5, 0.42);
  let blSideBlade = sdChromeSwoop(p, vec2f(4.8, h - rArc - 6.0), vec2f(12.5, h - rArc - 44.0), vec2f(3.2, h - rArc - 108.0), 5.2, 3.6, 0.35);
  let blBotBlade = sdChromeSwoop(p, vec2f(rArc + 2.0, h - 5.0), vec2f(rArc + 48.0, h - 12.5), vec2f(rArc + 104.0, h - 3.5), 5.4, 3.6, 0.35);
  var dBL = smin(smin(blArc, blSideBlade, 4.2), blBotBlade, 4.2);
  dBL = smax(dBL, -sdPiercing(p, vec2f(kDiag + 3.5, h - kDiag - 3.5), vec2f(5.0, 2.3), 0.78), 1.1);
  dBL = smax(dBL, -sdPiercing(p, vec2f(6.8, h - rArc - 26.0), vec2f(2.1, 5.2), -0.12), 1.0);

  let brArc = sdChromeSwoop(p, vec2f(w - rArc - 64.0, h - 3.0), vec2f(w + 18.0, h + 18.0), vec2f(w - 3.0, h - rArc - 62.0), 0.42, 12.5, 0.40);
  let brSideBlade = sdChromeSwoop(p, vec2f(w - 4.8, h - rArc - 6.0), vec2f(w - 12.5, h - rArc - 44.0), vec2f(w - 3.2, h - rArc - 108.0), 5.2, 3.6, 0.35);
  let brBotBlade = sdChromeSwoop(p, vec2f(w - rArc - 2.0, h - 5.0), vec2f(w - rArc - 48.0, h - 12.5), vec2f(w - rArc - 104.0, h - 3.5), 5.4, 3.6, 0.35);
  var dBR = smin(smin(brArc, brSideBlade, 4.2), brBotBlade, 4.2);
  dBR = smax(dBR, -sdPiercing(p, vec2f(w - kDiag - 3.5, h - kDiag - 3.5), vec2f(5.0, 2.3), -0.78), 1.1);
  dBR = smax(dBR, -sdPiercing(p, vec2f(w - 6.8, h - rArc - 26.0), vec2f(2.1, 5.2), 0.12), 1.0);

  dFrame = smin(dFrame, dTL, 5.5);
  dFrame = smin(dFrame, dTR, 5.5);
  dFrame = smin(dFrame, dBL, 6.5);
  dFrame = smin(dFrame, dBR, 6.5);

  return smax(dFrame, dOuter, 2.0);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let cornerR = max(uniforms.cornerRadius, 0.0);

  let edgeX = min(p.x, sizePt.x - p.x);
  let edgeY = min(p.y, sizePt.y - p.y);
  if (edgeX > 62.0 && edgeY > 62.0) {
    return vec4f(0.0);
  }

  let dFrame = sdDisplayBezel(p, sizePt, cornerR);
  let inFrame = clamp(0.5 - dFrame, 0.0, 1.0);
  let innerGlow = (1.0 - smoothstep(-0.5, 7.5, dFrame - 0.8)) * (1.0 - inFrame);
  if (inFrame <= 0.001 && innerGlow <= 0.001) {
    return vec4f(0.0);
  }

  if (inFrame > 0.001) {
    let e = vec2f(0.45, 0.0);
    let grad = normalize(vec2f(
      sdDisplayBezel(p + e.xy, sizePt, cornerR) - sdDisplayBezel(p - e.xy, sizePt, cornerR),
      sdDisplayBezel(p + e.yx, sizePt, cornerR) - sdDisplayBezel(p - e.yx, sizePt, cornerR)
    ) + vec2f(1e-5, 0.0));
    let col = shadeSculptedChrome(dFrame, grad, p, sizePt, 10.0, uniforms.tiltX, uniforms.tiltY, dark, 0.65);
    return vec4f(col, inFrame);
  }

  return vec4f(vec3f(0.01, 0.03, 0.02), innerGlow * mix(0.28, 0.60, dark));
}
`

// ── 8. Sculptural Cyber-Chrome Section Card (sweeping pierced armor hugging the edges, content 100% clear!) ──
export const CHROME_SECTION_WGSL = `
${CHROME_ENV_COMMON}

fn sdSectionMass(p: vec2f, sizePt: vec2f) -> f32 {
  let w = sizePt.x;
  let h = sizePt.y;
  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(2.0, 2.0);
  let rOuter = min(22.0, min(b.x, b.y));
  let dOuter = sdRoundedBox(p - c, b, rOuter);
  let dInner = sdRoundedBox(p - c, b - vec2f(3.6, 3.6), max(rOuter - 3.4, 10.0));
  var dMass = max(dOuter, -dInner);

  // TOP-RIGHT HEAVY CYBER-SIGILISM CROWN (leaves top-left title row 100% unobstructed!)
  let topSweep = min(w * 0.58, 210.0);
  let sideSweep = min(h * 0.42, 138.0);
  let trWing = sdChromeSwoop(p, vec2f(w - topSweep, 4.2), vec2f(w - 7.0, 7.0), vec2f(w - 4.5, sideSweep), 0.45, 17.5, 0.45);
  let trForkA = sdChromeSwoop(p, vec2f(w - 18.0, 11.0), vec2f(w - 64.0, 19.0), vec2f(w - min(w * 0.44, 154.0), 5.0), 8.2, 5.2, 0.38);
  let trForkB = sdChromeSwoop(p, vec2f(w - 10.0, 20.0), vec2f(w - 20.0, min(h * 0.24, 76.0)), vec2f(w - 6.0, min(h * 0.36, 114.0)), 7.2, 4.4, 0.35);
  var dTR = smin(smin(trWing, trForkA, 5.2), trForkB, 4.6);
  dTR = smax(dTR, -sdPiercing(p, vec2f(w - 18.0, 16.0), vec2f(6.6, 3.6), 0.62), 1.6);
  dTR = smax(dTR, -sdPiercing(p, vec2f(w - 44.0, 10.5), vec2f(5.2, 2.3), 0.16), 1.3);

  // BOTTOM-RIGHT + BOTTOM-LEFT BALANCED CYBER-CHROME PEDESTAL (sculptural mass along bottom lip!)
  let brWing = sdChromeSwoop(p, vec2f(w - topSweep * 0.92, h - 4.5), vec2f(w - 7.5, h - 8.5), vec2f(w - 4.5, h - sideSweep), 0.45, 19.0, 0.45);
  let brForkA = sdChromeSwoop(p, vec2f(w - 20.0, h - 13.0), vec2f(w - 66.0, h - 24.0), vec2f(w - min(w * 0.46, 162.0), h - 5.5), 9.0, 5.8, 0.38);
  let brForkB = sdChromeSwoop(p, vec2f(w - 11.0, h - 22.0), vec2f(w - 22.0, h - min(h * 0.24, 78.0)), vec2f(w - 6.0, h - min(h * 0.36, 116.0)), 7.8, 4.8, 0.35);
  var dBR = smin(smin(brWing, brForkA, 5.5), brForkB, 4.8);
  dBR = smax(dBR, -sdPiercing(p, vec2f(w - 20.0, h - 18.0), vec2f(7.2, 3.8), -0.60), 1.6);
  dBR = smax(dBR, -sdPiercing(p, vec2f(w - 48.0, h - 12.0), vec2f(5.4, 2.5), -0.18), 1.3);

  // BOTTOM-LEFT COUNTER-SWOOPING RAZOR CRADLE
  let blWing = sdChromeSwoop(p, vec2f(4.5, h - min(h * 0.34, 112.0)), vec2f(7.5, h - 8.5), vec2f(min(w * 0.42, 148.0), h - 4.5), 0.42, 14.5, 0.45);
  let blFork = sdChromeSwoop(p, vec2f(16.0, h - 11.0), vec2f(48.0, h - 20.0), vec2f(min(w * 0.32, 112.0), h - 5.0), 7.2, 4.6, 0.35);
  var dBL = smin(blWing, blFork, 4.8);
  dBL = smax(dBL, -sdPiercing(p, vec2f(16.0, h - 15.0), vec2f(5.6, 3.0), 0.60), 1.4);

  // SLEEK TOP-LEFT RAZOR CORNER CLAW (stays tight to the corner — NEVER crosses the first title!)
  let tlTip = sdChromeSwoop(p, vec2f(4.5, min(58.0, h * 0.24)), vec2f(6.5, 6.5), vec2f(72.0, 4.2), 0.40, 8.0, 0.42);

  dMass = smin(dMass, dTR, 7.5);
  dMass = smin(dMass, dBR, 8.0);
  dMass = smin(dMass, dBL, 7.0);
  dMass = smin(dMass, tlTip, 4.5);

  return smax(dMass, dOuter - 1.5, 3.2);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);

  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(2.0, 2.0);
  let rOuter = min(22.0, min(b.x, b.y));
  let innerMin = vec2f(5.0, 5.0);
  let innerMax = sizePt - vec2f(5.0, 5.0);
  let dInner = sdRoundedBox(p - c, b - vec2f(3.2, 3.2), max(rOuter - 3.2, 10.0));
  // fast-path: 75%+ of a card is pure interior glass far from corner chrome wings — skip all Bezier SDFs
  if (dInner < -34.0) {
    return vec4f(shadeGreenGlass(p, innerMin, innerMax, dInner, 99.0, dark, uniforms.tiltX, uniforms.tiltY), 1.0);
  }
  let dMass = sdSectionMass(p, sizePt);

  let inInner = clamp(0.5 - dInner, 0.0, 1.0);
  let inMass = clamp(0.5 - dMass, 0.0, 1.0);
  let dropShadow = (1.0 - smoothstep(-0.5, 7.0, dMass - 1.2)) * (1.0 - inMass) * (1.0 - inInner);

  if (inInner <= 0.001 && inMass <= 0.001 && dropShadow <= 0.001) {
    return vec4f(0.0);
  }

  var rgb = vec3f(0.0);
  var alpha = 0.0;

  if (inInner > 0.001) {
    rgb = shadeGreenGlass(p, innerMin, innerMax, dInner, dMass, dark, uniforms.tiltX, uniforms.tiltY);
    alpha = inInner;
  }

  if (inMass > 0.001) {
    let e = vec2f(0.45, 0.0);
    let grad = normalize(vec2f(
      sdSectionMass(p + e.xy, sizePt) - sdSectionMass(p - e.xy, sizePt),
      sdSectionMass(p + e.yx, sizePt) - sdSectionMass(p - e.yx, sizePt)
    ) + vec2f(1e-5, 0.0));
    let chrome = shadeSculptedChrome(dMass, grad, p, sizePt, 10.0, uniforms.tiltX, uniforms.tiltY, dark, 0.88);
    rgb = mix(rgb, chrome, inMass);
    alpha = max(alpha, inMass);
  }

  if (dropShadow > 0.001 && alpha < 0.99) {
    let sa = dropShadow * mix(0.32, 0.66, dark);
    rgb = mix(vec3f(0.01, 0.03, 0.02), rgb, alpha);
    alpha = max(alpha, sa);
  }

  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), clamp(alpha, 0.0, 1.0));
}
`

// ── 9. Sculptural Cyber-Chrome Floating Capsule Dock (pierced end-pods hugging ends, tab labels 100% clear!) ──
export const CHROME_DOCK_WGSL = `
${CHROME_ENV_COMMON}

fn sdDockMass(p: vec2f, sizePt: vec2f) -> f32 {
  let w = sizePt.x;
  let h = sizePt.y;
  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(2.0, 2.0);
  let rOuter = min(b.y, 24.0);
  let dOuter = sdRoundedBox(p - c, b, rOuter);
  let dInner = sdRoundedBox(p - c, b - vec2f(3.4, 3.0), max(rOuter - 3.0, 10.0));
  var dMass = max(dOuter, -dInner);

  // LEFT & RIGHT SLEEK CHROME END-CAPS hugging strictly the outer curved pill ends — zero knot, tab badges 100% clear!
  let leftPod = sdChromeSwoop(p, vec2f(w * 0.14, 2.4), vec2f(-16.0, h * 0.5), vec2f(w * 0.14, h - 2.4), 0.38, 6.6, 0.38);
  let leftFork = sdChromeSwoop(p, vec2f(12.0, 4.0), vec2f(w * 0.18, 2.0), vec2f(w * 0.36, 3.4), 3.8, 2.6, 0.32);
  var dLeft = smin(leftPod, leftFork, 3.4);

  let rightPod = sdChromeSwoop(p, vec2f(w * 0.86, 2.4), vec2f(w + 16.0, h * 0.5), vec2f(w * 0.86, h - 2.4), 0.38, 6.6, 0.38);
  let rightFork = sdChromeSwoop(p, vec2f(w - 12.0, h - 4.0), vec2f(w * 0.82, h - 2.0), vec2f(w * 0.64, h - 3.4), 3.8, 2.6, 0.32);
  var dRight = smin(rightPod, rightFork, 3.4);

  dMass = smin(dMass, dLeft, 5.0);
  dMass = smin(dMass, dRight, 5.0);
  return smax(dMass, dOuter - 1.0, 3.2);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);

  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(2.5, 2.0);
  let rOuter = min(b.y, 24.0);
  let innerMin = vec2f(5.5, 4.5);
  let innerMax = sizePt - vec2f(5.5, 4.5);
  let dInner = sdRoundedBox(p - c, b - vec2f(3.2, 3.0), max(rOuter - 3.0, 10.0));
  if (dInner < -14.0 && p.x > 26.0 && p.x < sizePt.x - 26.0) {
    return vec4f(shadeGreenGlass(p, innerMin, innerMax, dInner, 99.0, dark, uniforms.tiltX, uniforms.tiltY), 1.0);
  }
  let dMass = sdDockMass(p, sizePt);

  let inInner = clamp(0.5 - dInner, 0.0, 1.0);
  let inMass = clamp(0.5 - dMass, 0.0, 1.0);
  let dropShadow = (1.0 - smoothstep(-0.5, 6.5, dMass - 1.2)) * (1.0 - inMass) * (1.0 - inInner);

  if (inInner <= 0.001 && inMass <= 0.001 && dropShadow <= 0.001) {
    return vec4f(0.0);
  }

  var rgb = vec3f(0.0);
  var alpha = 0.0;

  if (inInner > 0.001) {
    rgb = shadeGreenGlass(p, innerMin, innerMax, dInner, dMass, dark, uniforms.tiltX, uniforms.tiltY);
    alpha = inInner;
  }

  if (inMass > 0.001) {
    let e = vec2f(0.45, 0.0);
    let grad = normalize(vec2f(
      sdDockMass(p + e.xy, sizePt) - sdDockMass(p - e.xy, sizePt),
      sdDockMass(p + e.yx, sizePt) - sdDockMass(p - e.yx, sizePt)
    ) + vec2f(1e-5, 0.0));
    let chrome = shadeSculptedChrome(dMass, grad, p, sizePt, 9.0, uniforms.tiltX, uniforms.tiltY, dark, 0.90);
    rgb = mix(rgb, chrome, inMass);
    alpha = max(alpha, inMass);
  }

  if (dropShadow > 0.001 && alpha < 0.99) {
    let sa = dropShadow * mix(0.32, 0.68, dark);
    rgb = mix(vec3f(0.01, 0.03, 0.02), rgb, alpha);
    alpha = max(alpha, sa);
  }

  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), clamp(alpha, 0.0, 1.0));
}
`

// ── 10. Sculpted Cyber-Chrome Claws Embracing a Glowing Emerald-Glass User Bubble ──
export const CHROME_BUBBLE_WGSL = `
${CHROME_ENV_COMMON}

fn sdBubbleMass(p: vec2f, sizePt: vec2f) -> f32 {
  let w = sizePt.x;
  let h = sizePt.y;
  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(1.4, 1.4);
  let rOuter = min(16.0, min(b.x, b.y));
  let dOuter = sdRoundedBox(p - c, b, rOuter);
  let dInner = sdRoundedBox(p - c, b - vec2f(2.6, 2.6), max(rOuter - 2.6, 7.0));
  var dMass = max(dOuter, -dInner);

  // sleek corner claws hugging outer top-left & bottom-right curves cleanly clear of bubble text
  let tlClaw = sdChromeSwoop(p, vec2f(3.0, min(h * 0.62, 26.0)), vec2f(4.2, 4.2), vec2f(min(w * 0.36, 58.0), 2.8), 0.38, 7.2, 0.40);
  let brClaw = sdChromeSwoop(p, vec2f(w - min(w * 0.38, 62.0), h - 2.8), vec2f(w - 4.2, h - 4.2), vec2f(w - 3.0, h - min(h * 0.64, 28.0)), 0.40, 8.2, 0.38);

  dMass = smin(dMass, tlClaw, 4.0);
  dMass = smin(dMass, brClaw, 4.0);
  return smax(dMass, dOuter - 1.2, 2.5);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);

  let c = sizePt * 0.5;
  let b = sizePt * 0.5 - vec2f(1.4, 1.4);
  let rOuter = min(16.0, min(b.x, b.y));
  let innerMin = vec2f(3.8, 3.8);
  let innerMax = sizePt - vec2f(3.8, 3.8);
  let dInner = sdRoundedBox(p - c, b - vec2f(2.4, 2.4), max(rOuter - 2.4, 7.0));
  // fast-path: interior chat bubble glass skips Bezier claws completely during scroll
  if (dInner < -14.0) {
    return vec4f(shadeGreenGlass(p, innerMin, innerMax, dInner, 99.0, dark, 0.0, 0.0), 1.0);
  }
  let dMass = sdBubbleMass(p, sizePt);

  let inInner = clamp(0.5 - dInner, 0.0, 1.0);
  let inMass = clamp(0.5 - dMass, 0.0, 1.0);
  if (inInner <= 0.001 && inMass <= 0.001) {
    return vec4f(0.0);
  }

  var rgb = vec3f(0.0);
  var alpha = 0.0;

  if (inInner > 0.001) {
    rgb = shadeGreenGlass(p, innerMin, innerMax, dInner, dMass, dark, 0.0, 0.0);
    alpha = inInner;
  }

  if (inMass > 0.001) {
    let e = vec2f(0.38, 0.0);
    let grad = normalize(vec2f(
      sdBubbleMass(p + e.xy, sizePt) - sdBubbleMass(p - e.xy, sizePt),
      sdBubbleMass(p + e.yx, sizePt) - sdBubbleMass(p - e.yx, sizePt)
    ) + vec2f(1e-5, 0.0));
    let chrome = shadeSculptedChrome(dMass, grad, p, sizePt, 6.0, 0.0, 0.0, dark, 0.90);
    rgb = mix(rgb, chrome, inMass);
    alpha = max(alpha, inMass);
  }

  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), clamp(alpha, 0.0, 1.0));
}
`

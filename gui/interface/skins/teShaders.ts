// 3D physically-lit WGSL shaders for the Teenage Engineering hardware skin,
// ported directly from Contrast's native hardware materials:
//   1. METAL_PLATE_WGSL  — bead-blasted anodized aluminum ground plate
//   2. GLASS_TOP_WGSL    — full-bleed flushed black glass body under the safe area
//   3. GLASS_COVER_WGSL  — flat chamfer + studio softbox + strip light + live tilt
//   4. CHAT_ROLLOFF_WGSL — recessed milled gap + 3D cylindrical metal roll-off lip
//                          bending live scrolling chat text via sample_backdrop()
//   5. KEYCAP_3D_WGSL    — physically-lit 3D sculpted matte PBT/ABS keycap with
//                          concave finger dish, beveled shoulder, spring-driven travel,
//                          dynamic skirt compression, and off-center thumb tilt

// full-bleed flushed black cover glass body matching Contrast's GlassTop.native.tsx:
// sits under the safe area with concentric display top corners, 9pt bottom corners,
// recessed black outer seam, radial title glow, and top bezel overhang shade.
export const GLASS_TOP_WGSL = `
fn sdTopGlass(p: vec2f, boxMin: vec2f, boxMax: vec2f, topR: f32, bottomR: f32) -> f32 {
  let c = (boxMin + boxMax) * 0.5;
  let b = (boxMax - boxMin) * 0.5;
  let q0 = p - c;
  let r = select(bottomR, topR, q0.y < 0.0);
  let clampedR = min(r, min(b.x, b.y));
  let q = abs(q0) - b + vec2f(clampedR);
  return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - clampedR;
}

fn cover(d: f32) -> f32 {
  return clamp(0.5 - d, 0.0, 1.0);
}

fn overStraight(dst: vec4f, rgb: vec3f, a: f32) -> vec4f {
  let outA = a + dst.a * (1.0 - a);
  if (outA <= 0.0001) {
    return vec4f(0.0);
  }
  let outRgb = (rgb * a + dst.rgb * dst.a * (1.0 - a)) / outA;
  return vec4f(outRgb, outA);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let edgeGap = uniforms.edgeGap;
  let lipBelow = uniforms.lipBelow;
  let boxMin = vec2f(edgeGap, edgeGap);
  let boxMax = vec2f(sizePt.x - edgeGap, sizePt.y - lipBelow);
  let topR = uniforms.topRadius;
  let bottomR = uniforms.bottomRadius;

  let d = sdTopGlass(p, boxMin, boxMax, topR, bottomR);
  let inside = cover(d);
  if (inside <= 0.001) {
    return vec4f(0.0);
  }

  // obsidian glass floor with subtle radial LCD backlight bloom behind the slug
  var g = vec3f(0.018);
  let glowCenter = vec2f(sizePt.x * 0.5, uniforms.glowY);
  let gd = (p - glowCenter) / vec2f(120.0, 28.0);
  g += vec3f(0.048, 0.050, 0.056) * exp(-dot(gd, gd) * 1.5);

  // subtle shade under the top bezel overhang
  let dShade = sdTopGlass(p - vec2f(0.0, 4.0), boxMin, boxMax, topR, bottomR);
  let shadeMask = 1.0 - smoothstep(-8.0, 8.0, -dShade - 4.0);
  g *= 1.0 - 0.36 * shadeMask;

  return vec4f(clamp(g, vec3f(0.0), vec3f(1.0)), inside);
}
`

// 3D studio reflection & flat chamfer overlay matching Contrast's GlassCover.native.tsx:
// sits OVER the LCD slug & status readout, reflecting a key softbox + strip light
// + crisp optical chamfer rim that deflects live with device tilt.
export const GLASS_COVER_WGSL = `
fn sdTopGlass(p: vec2f, boxMin: vec2f, boxMax: vec2f, topR: f32, bottomR: f32) -> f32 {
  let c = (boxMin + boxMax) * 0.5;
  let b = (boxMax - boxMin) * 0.5;
  let q0 = p - c;
  let r = select(bottomR, topR, q0.y < 0.0);
  let clampedR = min(r, min(b.x, b.y));
  let q = abs(q0) - b + vec2f(clampedR);
  return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - clampedR;
}

fn hash21(p: vec2f) -> f32 {
  return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

fn valueNoise(p: vec2f) -> f32 {
  let i = floor(p);
  let f = fract(p);
  let u = f * f * (3.0 - 2.0 * f);
  return mix(
    mix(hash21(i), hash21(i + vec2f(1.0, 0.0)), u.x),
    mix(hash21(i + vec2f(0.0, 1.0)), hash21(i + vec2f(1.0, 1.0)), u.x),
    u.y
  );
}

fn softbox(q: vec2f, center: vec2f, extent: vec2f, spin: f32, soft: f32, falloff: f32) -> f32 {
  let d = q - center;
  let c = cos(spin);
  let s = sin(spin);
  let local = vec2f(d.x * c + d.y * s, d.y * c - d.x * s);
  let edge = abs(local) - extent;
  let inside = 1.0 - smoothstep(-soft, soft, max(edge.x, edge.y));
  let along = clamp(local.y / (extent.y * 2.0) + 0.5, 0.0, 1.0);
  return inside * mix(1.0, falloff, along);
}

fn studio(ray: vec3f, dark: f32) -> f32 {
  var lights = 0.0;
  if (ray.z > 0.05) {
    let q = ray.xy * (10.0 / ray.z);
    lights =
      softbox(q, vec2f(-2.0, 3.0), vec2f(1.65, 1.15), 0.6, 0.035, 0.35) * 3.5 +
      softbox(q, vec2f(0.95, 2.3), vec2f(0.045, 1.2), 0.1, 0.012, 0.5) * 2.5;
  }
  let ceiling = smoothstep(0.3, 0.75, ray.y) * mix(0.45, 1.0, 1.0 - smoothstep(-0.6, 0.6, ray.x)) * 2.0;
  let page = smoothstep(0.3, 0.75, -ray.y) * mix(1.5, 0.225, dark);
  let walls = smoothstep(0.4, 0.85, abs(ray.x)) * mix(2.0, 0.8, smoothstep(-0.2, 0.2, ray.x));
  return lights + ceiling + page + walls;
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let edgeGap = uniforms.edgeGap;
  let lipBelow = uniforms.lipBelow;
  let boxMin = vec2f(edgeGap, edgeGap);
  let boxMax = vec2f(sizePt.x - edgeGap, sizePt.y - lipBelow);
  let topR = uniforms.topRadius;
  let bottomR = uniforms.bottomRadius;

  let d = sdTopGlass(p, boxMin, boxMax, topR, bottomR);
  let inside = clamp(0.5 - d, 0.0, 1.0);
  if (inside <= 0.001) {
    return vec4f(0.0);
  }

  let e = vec2f(0.5, 0.0);
  let grad = vec2f(
    sdTopGlass(p + e.xy, boxMin, boxMax, topR, bottomR) - sdTopGlass(p - e.xy, boxMin, boxMax, topR, bottomR),
    sdTopGlass(p + e.yx, boxMin, boxMax, topR, bottomR) - sdTopGlass(p - e.yx, boxMin, boxMax, topR, bottomR)
  );
  let outward = normalize(grad + vec2f(1e-5, 0.0));

  // crisp 1.35pt flat optical chamfer bevel catching bright studio rim light
  let slope = 1.55 * clamp((d + 1.35) / 0.42 + 0.5, 0.0, 1.0);
  let normal = normalize(vec3f(outward.x * slope, -outward.y * slope, 1.0));
  let screenCenter = vec2f(sizePt.x * 0.5, 420.0);
  let view = normalize(vec3f(p.x - screenCenter.x, screenCenter.y - p.y, -1600.0));
  var ray = reflect(view, normal);
  ray = normalize(vec3f(
    ray.x + ray.z * uniforms.tiltX * 0.6,
    ray.y - ray.z * uniforms.tiltY * 0.6,
    ray.z
  ));

  let ndotv = clamp(dot(-view, normal), 0.0, 1.0);
  let fresnel = 0.04 + 0.96 * pow(max(1.0 - ndotv, 0.0), 5.0);
  var light = studio(ray, uniforms.dark) * fresnel;

  // diagonal soft studio reflection + crisp top-right strip highlight across the cover glass
  let diag = uv.x * 0.72 + uv.y * 0.62;
  let band = (1.0 - smoothstep(0.14, 0.48, diag)) * (1.0 - uv.y * 0.55) * mix(0.11, 0.085, uniforms.dark);
  let strip = (1.0 - smoothstep(0.0, 0.018, abs(uv.x - 0.78 + uv.y * 0.12))) * mix(0.065, 0.05, uniforms.dark);
  // crisp mineral-glass lower edge internal reflection catching the bright aluminum below
  let bottomEdge = smoothstep(-2.2, -0.25, d) * smoothstep(0.0, 0.6, outward.y);
  light += band + strip + bottomEdge * mix(0.17, 0.09, uniforms.dark);

  let smudge = valueNoise(p / 46.0) * 0.6 + valueNoise(p / 17.0) * 0.4;
  let dust = step(0.9965, hash21(floor(p * 1.5))) * 0.45;
  light = light * mix(0.74, 1.18, smudge) + dust * fresnel;

  // UI.Shader expects straight RGBA and premultiplies on output.
  // Convert Contrast's premultiplied smoked-glass result (rgb, max(SMOKE, rgb))
  // to straight RGBA so specular & chamfer highlights are never quadratically dimmed.
  let premulRgb = clamp(vec3f(light), vec3f(0.0), vec3f(1.0));
  let premulAlpha = clamp(max(0.18, max(premulRgb.r, max(premulRgb.g, premulRgb.b))), 0.0, 0.92);
  let straightRgb = premulRgb / max(premulAlpha, 0.001);
  return vec4f(straightRgb, premulAlpha * inside);
}
`

// 3D cylindrical metal roll-off lip + prominent milled gap directly below the black glass LCD.
// Runs via UI.ShaderEffect (sample_backdrop) sitting between the scrolling chat feed (z=1)
// and the black glass LCD (z=3..5), so it captures unobstructed live scrolling text above the
// seam and physically bends, foreshortens, and shades it as the aluminum housing rounds down
// into the recessed slot.
export const CHAT_ROLLOFF_WGSL = `
fn sdTopGlass(p: vec2f, boxMin: vec2f, boxMax: vec2f, topR: f32, bottomR: f32) -> f32 {
  let c = (boxMin + boxMax) * 0.5;
  let b = (boxMax - boxMin) * 0.5;
  let q0 = p - c;
  let r = select(bottomR, topR, q0.y < 0.0);
  let clampedR = min(r, min(b.x, b.y));
  let q = abs(q0) - b + vec2f(clampedR);
  return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - clampedR;
}

fn hash21(p: vec2f) -> f32 {
  return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

fn sampleBackdropBilinear(uv: vec2f) -> vec4f {
  let size = uniforms.resolution;
  let coord = uv * size - vec2f(0.5);
  let base = floor(coord);
  let f = fract(coord);
  let inv = vec2f(1.0) / max(size, vec2f(1.0));
  let c00 = sample_backdrop((base + vec2f(0.5, 0.5)) * inv);
  let c10 = sample_backdrop((base + vec2f(1.5, 0.5)) * inv);
  let c01 = sample_backdrop((base + vec2f(0.5, 1.5)) * inv);
  let c11 = sample_backdrop((base + vec2f(1.5, 1.5)) * inv);
  return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

// 3-tap vertical anisotropic filter along the foreshortened cylinder arc so curved
// text stays sharp and shimmer-free even near grazing angles.
fn sampleBackdropAniso(uv: vec2f, stretch: f32) -> vec4f {
  let dy = min(stretch, 4.0) * 0.34 / max(uniforms.resolution.y, 1.0);
  let c0 = sampleBackdropBilinear(uv - vec2f(0.0, dy));
  let c1 = sampleBackdropBilinear(uv);
  let c2 = sampleBackdropBilinear(uv + vec2f(0.0, dy));
  return c0 * 0.25 + c1 * 0.5 + c2 * 0.25;
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = uniforms.dark;

  let gapHeight = uniforms.gapHeight;
  let rollHeight = uniforms.rollHeight;
  let lcdHeight = uniforms.lcdHeight;
  let edgeGap = uniforms.edgeGap;
  let topR = uniforms.topRadius;
  let bottomR = uniforms.bottomRadius;

  // shares top: 0 coordinate space with chat.lcd.top & chat.lcd.cover so the milled
  // pocket seam and sharp 3D curved aluminum lip wrap continuously around the glass
  // bottom edge, 9pt bottom corners, and 4pt side/top bezel rails with zero corner gap.
  let boxMin = vec2f(edgeGap, edgeGap);
  let boxMax = vec2f(sizePt.x - edgeGap, lcdHeight);
  let dGlass = sdTopGlass(p, boxMin, boxMax, topR, bottomR);

  // inside the black glass LCD is left transparent for chat.lcd.top / cover above
  if (dGlass <= -0.5) {
    return vec4f(0.0);
  }

  // outward unit normal of the continuous glass pocket contour
  let eps = vec2f(0.5, 0.0);
  let grad = vec2f(
    sdTopGlass(p + eps.xy, boxMin, boxMax, topR, bottomR) - sdTopGlass(p - eps.xy, boxMin, boxMax, topR, bottomR),
    sdTopGlass(p + eps.yx, boxMin, boxMax, topR, bottomR) - sdTopGlass(p - eps.yx, boxMin, boxMax, topR, bottomR)
  );
  let outward = normalize(grad + vec2f(1e-5, 0.0));

  // tight machined pocket groove hugging the exact glass contour (slightly wider along
  // the bottom lip, crisp 1.1pt hairline up the 4pt side & top rails)
  let bottomWeight = smoothstep(-0.15, 0.75, outward.y);
  let seamW = mix(1.05, gapHeight, bottomWeight);

  let gapFloor = mix(vec3f(0.014, 0.014, 0.017), vec3f(0.005, 0.005, 0.007), dark);
  let gapRim = mix(vec3f(0.048, 0.049, 0.053), vec3f(0.018, 0.019, 0.022), dark);
  if (dGlass < seamW - 0.35) {
    let tSeam = clamp(dGlass / max(seamW, 0.5), 0.0, 1.0);
    let trench = mix(gapFloor, gapRim, sin(tSeam * 3.14159) * smoothstep(0.0, 0.45, tSeam) * 0.55);
    return vec4f(trench, 1.0);
  }

  // distance outward from the pocket seam into the surrounding machined aluminum lip
  let dSeam = max(dGlass - seamW, 0.0);
  // sharp tight 3D radius along the bottom & corners; compact 3pt machined chamfer on side/top rails
  let localRoll = mix(3.4, rollHeight, smoothstep(-0.2, 0.65, outward.y));
  let u = clamp(1.0 - dSeam / max(localRoll, 1.0), 0.0, 1.0);

  // bead-blasted aluminum base matching METAL_PLATE_WGSL for top & side bezel rails
  let screenUvY = clamp(p.y / 874.0, 0.0, 1.0);
  let plateDist = length((vec2f(uv.x, screenUvY) - vec2f(0.12, 0.0)) * vec2f(1.0, 1.2));
  let plateSheen = (1.0 - smoothstep(0.0, 1.15, plateDist)) * mix(0.055, 0.032, dark);
  let plateFalloff = smoothstep(0.45, 1.35, plateDist) * mix(0.032, 0.025, dark);
  let plateBase = mix(vec3f(0.845, 0.845, 0.838), vec3f(0.098, 0.098, 0.102), dark)
    + vec3f(plateSheen - plateFalloff);

  // outside the roll lip: keep top/side bezel rails opaque aluminum, leave chat area transparent
  let inTopOrSideBezel = 1.0 - smoothstep(boxMax.y - bottomR * 0.35, boxMax.y + 1.5, p.y);
  if (u <= 0.0005) {
    if (inTopOrSideBezel > 0.001) {
      let px0 = floor(uv * uniforms.resolution);
      let tooth0 = (hash21(px0) - 0.5) * mix(0.024, 0.018, dark);
      return vec4f(clamp(plateBase + vec3f(tooth0), vec3f(0.0), vec3f(1.0)), inTopOrSideBezel);
    }
    return vec4f(0.0);
  }

  // sharp quarter-cylinder surface rolling away around the contour into the recessed seam
  let thetaMax = 1.38;
  let sinMax = sin(thetaMax);
  let R = localRoll / sinMax;
  let sinTheta = clamp(u * sinMax, 0.0, 0.985);
  let theta = asin(sinTheta);
  let cosTheta = sqrt(max(1.0 - sinTheta * sinTheta, 0.001));

  // live scrolling chat text bends sharply up along the bottom lip & bottom corner arc;
  // above the bottom corner arc (the 4pt side & top bezel rails), paint solid machined aluminum.
  let feedBlend = smoothstep(boxMax.y - bottomR * 0.45, boxMax.y + 1.2, p.y)
    * smoothstep(edgeGap * 0.6, edgeGap + 3.0, p.x)
    * smoothstep(edgeGap * 0.6, edgeGap + 3.0, sizePt.x - p.x);

  var rgb = plateBase;
  if (feedBlend > 0.001) {
    let sFromTangent = localRoll - dSeam;
    let arcFromTangent = R * theta;
    let unroll = max(arcFromTangent - sFromTangent, 0.0);
    let depthZ = R * (1.0 - cosTheta);
    let perspScale = 1.0 + depthZ / 720.0;
    let srcP = p - outward * unroll;
    let srcX = sizePt.x * 0.5 + (srcP.x - sizePt.x * 0.5) * perspScale;
    let srcUv = clamp(vec2f(srcX, srcP.y) / sizePt, vec2f(0.001), vec2f(0.999));
    let sampled = sampleBackdropAniso(srcUv, 1.0 / max(cosTheta, 0.25));
    rgb = mix(plateBase, sampled.rgb, feedBlend);
  }

  // 3D normal wraps continuously around the bottom, 9pt bottom corners, and 4pt side rails!
  let env = smoothstep(0.0, 0.38, u);
  let N = normalize(vec3f(-outward.x * sinTheta, -outward.y * sinTheta, cosTheta));
  let V = vec3f(0.0, 0.0, 1.0);
  let L = normalize(vec3f(-0.18, -0.70, 0.69));
  let H = normalize(L + V);

  let specBroad = max(pow(max(dot(N, H), 0.0), 8.0) - pow(max(H.z, 0.0), 8.0), 0.0) * env;
  let specTight = max(pow(max(dot(N, H), 0.0), 28.0) - pow(max(H.z, 0.0), 28.0), 0.0) * env;

  let luma = dot(rgb, vec3f(0.299, 0.587, 0.114));
  let surfaceMask = mix(
    mix(0.22, 1.0, smoothstep(0.18, 0.72, luma)),
    mix(1.0, 0.30, smoothstep(0.25, 0.80, luma)),
    dark
  );
  let xBias = 1.0 + (0.35 - uv.x) * 0.16;
  let sheenStrength = mix(0.12, 0.11, dark) * specBroad + mix(0.065, 0.065, dark) * specTight;
  let sheenAdd = vec3f(1.0, 0.997, 0.990) * sheenStrength * surfaceMask * xBias;

  // crisp tight cylindrical shading & pocket AO (deeper right at the lip crest)
  let ndotl = max(dot(N, L), 0.0);
  let ndotlRatio = mix(1.0, clamp(ndotl / max(L.z, 0.001), 0.0, 1.08), env);
  let plunge = pow(u, 2.35);
  let cavityAO = mix(1.0, mix(0.24, 0.14, dark), plunge);
  let shadeMul = mix(1.0, ndotlRatio, 0.34) * cavityAO;

  let px = floor(uv * uniforms.resolution);
  let tooth = (hash21(px) - 0.5) * mix(0.016, 0.012, dark);

  rgb = rgb * shadeMul + sheenAdd * mix(1.0, cavityAO, 0.65) + vec3f(tooth);

  // crisp machined micro-edge glint right before dropping into the tight black groove
  let crestRim = smoothstep(0.84, 0.94, u) * (1.0 - smoothstep(0.96, 1.0, u));
  rgb += vec3f(mix(0.055, 0.045, dark) * crestRim);

  // anti-aliased merge into the tight recessed dark groove at dGlass == seamW
  let seamEdge = 1.0 - smoothstep(seamW - 0.35, seamW + 0.65, dGlass);
  rgb = mix(rgb, gapFloor, seamEdge);

  // invisible C2 feather where the curved bottom lip meets the flat scrolling chat below,
  // while keeping the top & 4pt side bezel rails 100% opaque aluminum.
  let outAlpha = max(inTopOrSideBezel, smoothstep(0.0, 0.24, u));
  return vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), outAlpha);
}
`

// bead-blasted anodized aluminum plate grain + subtle top-left studio falloff.
export const METAL_PLATE_WGSL = `
fn hash21(p: vec2f) -> f32 {
  return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

fn shade(uv: vec2f) -> vec4f {
  let dark = uniforms.dark;
  let baseLight = vec3f(0.845, 0.845, 0.838);
  let baseDark = vec3f(0.098, 0.098, 0.102);
  let base = mix(baseLight, baseDark, dark);

  // one light from top-left gently falling off toward bottom-right
  let dist = length((uv - vec2f(0.12, 0.0)) * vec2f(1.0, 1.2));
  let sheen = (1.0 - smoothstep(0.0, 1.15, dist)) * mix(0.055, 0.032, dark);
  let falloff = smoothstep(0.45, 1.35, dist) * mix(0.032, 0.025, dark);

  // uniform bead-blasted tooth (1 grain per physical pixel, no brush lines)
  let px = floor(uv * uniforms.resolution);
  let tooth = (hash21(px) - 0.5) * mix(0.024, 0.018, dark);

  let rgb = clamp(base + vec3f(sheen - falloff + tooth), vec3f(0.0), vec3f(1.0));
  return vec4f(rgb, 1.0);
}
`

// MPC-style flat-top precision pad seated tightly inside a soft-shaded gray recessed
// keywell (modeled on Contrast's `.hw-channel` + `.hw-keycap` flat molded pads).
// Pure neutral gray in light & dark mode; TE signal orange (#ec5b2b) when ready = 1.
export const KEYCAP_3D_WGSL = `
fn sdRoundedBox(p: vec2f, b: vec2f, r: f32) -> f32 {
  let cr = min(r, min(b.x, b.y));
  let q = abs(p) - b + vec2f(cr);
  return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - cr;
}

fn hash21(p: vec2f) -> f32 {
  return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

fn shade(uv: vec2f) -> vec4f {
  let dpr = max(uniforms.dpr, 1.0);
  let sizePt = uniforms.resolution / dpr;
  let p = uv * sizePt;
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let press = clamp(uniforms.press, 0.0, 1.0);
  let ready = clamp(uniforms.ready, 0.0, 1.0);
  let tiltX = clamp(uniforms.tiltX, -1.0, 1.0);
  let tiltY = clamp(uniforms.tiltY, -1.0, 1.0);

  // held, the cap drops its whole travel into its hole, as on contrast.dev
  let plunge = press * 3.0;
  let socketBottom = sizePt.y - 0.4;
  let capTopY = 0.45 + plunge;
  let capBotY = min(socketBottom, sizePt.y - 0.45 + plunge);
  let baseCenter = vec2f(sizePt.x * 0.5, (capTopY + capBotY) * 0.5);
  let baseHalf = vec2f(max(sizePt.x * 0.5 - 0.35, 4.0), max((capBotY - capTopY) * 0.5, 4.0));
  let baseR = 5.4;

  // flat MPC top face: crisp ~0.6pt top hairline bevel and shallow ~2.85pt front skirt
  // at rest that compresses cleanly down to ~0.7pt as the rigid pad sinks into the well.
  let rockShift = vec2f(tiltX * 0.32, tiltY * 0.22) * press;
  // the face ends above the foot whatever the travel, so its lower edge never cuts off
  let faceTop = capTopY + 0.55;
  let faceBot = capBotY - mix(2.85, 0.75, press);
  let topHalf = vec2f(max(baseHalf.x - 0.65, 3.0), max((faceBot - faceTop) * 0.5, 3.0));
  let topCenter = vec2f(sizePt.x * 0.5, faceTop + topHalf.y) + rockShift;
  let topR = 4.9;

  let dBase = sdRoundedBox(p - baseCenter, baseHalf, baseR);
  let dTop = sdRoundedBox(p - topCenter, topHalf, topR);

  // short subtle channel shadow cast down-right onto the gray recessed well floor
  let shOffset = vec2f(0.35, mix(0.85, 0.25, press));
  let dShadow = sdRoundedBox(p - (baseCenter + shOffset), baseHalf, baseR + 0.15);
  let shadowAlpha = (1.0 - smoothstep(-0.2, mix(1.4, 0.6, press), dShadow))
    * mix(mix(0.24, 0.48, dark), 0.0, press);

  // the channel floor the cap stands on, in the shade of its wall where the travel uncovers it
  let holeHalf = sizePt * 0.5;
  let dHole = sdRoundedBox(p - holeHalf, holeHalf - vec2f(0.1), baseR + 0.4);
  let holeAlpha = clamp(0.5 - dHole, 0.0, 1.0) * press * 0.9;
  let ground = max(shadowAlpha, holeAlpha);
  let groundRgb = vec3f(mix(0.6, 0.055, dark));

  let capAlpha = clamp(0.5 - dBase, 0.0, 1.0);
  if (capAlpha <= 0.001) {
    return vec4f(groundRgb * step(shadowAlpha, holeAlpha), ground);
  }

  // outward normals along the skirt and micro-chamfered top rim
  let eps = vec2f(0.4, 0.0);
  let gBase = vec2f(
    sdRoundedBox(p + eps.xy - baseCenter, baseHalf, baseR) - sdRoundedBox(p - eps.xy - baseCenter, baseHalf, baseR),
    sdRoundedBox(p + eps.yx - baseCenter, baseHalf, baseR) - sdRoundedBox(p - eps.yx - baseCenter, baseHalf, baseR)
  );
  let outBase = normalize(gBase + vec2f(1e-5, 0.0));

  let gTop = vec2f(
    sdRoundedBox(p + eps.xy - topCenter, topHalf, topR) - sdRoundedBox(p - eps.xy - topCenter, topHalf, topR),
    sdRoundedBox(p + eps.yx - topCenter, topHalf, topR) - sdRoundedBox(p - eps.yx - topCenter, topHalf, topR)
  );
  let outTop = normalize(gTop + vec2f(1e-5, 0.0));

  let skirtSpan = max(dTop - dBase, 0.001);
  let skirtZ = clamp(-dBase / skirtSpan, 0.0, 1.0);
  let onSkirt = smoothstep(-0.15, 0.65, dTop);

  // pure neutral gray MPC pad albedo (matching Contrast's --hw-keys-face #f1f1f0 / #262626)
  // + TE signal orange (#ec5b2b) when ready = 1
  let faceLight = vec3f(0.945, 0.945, 0.941);
  let faceDark = vec3f(0.176, 0.176, 0.184);
  let orangeLight = vec3f(0.925, 0.357, 0.169);
  let orangeDark = vec3f(0.885, 0.330, 0.152);
  let faceBase = mix(mix(faceLight, faceDark, dark), mix(orangeLight, orangeDark, dark), ready);

  // stepped matte side skirt color (crisp Contrast 3-step tone falloff, never muddy black)
  let sideTopLight = vec3f(0.812, 0.812, 0.804);
  let sideBotLight = vec3f(0.560, 0.560, 0.553);
  let sideTopDark = vec3f(0.125, 0.125, 0.132);
  let sideBotDark = vec3f(0.068, 0.068, 0.074);
  let orangeSideTop = mix(vec3f(0.760, 0.255, 0.095), vec3f(0.680, 0.220, 0.075), dark);
  let orangeSideBot = mix(vec3f(0.470, 0.135, 0.035), vec3f(0.390, 0.105, 0.025), dark);
  let skirtColor = mix(
    mix(mix(sideBotLight, sideTopLight, skirtZ), mix(sideBotDark, sideTopDark, skirtZ), dark),
    mix(orangeSideBot, orangeSideTop, skirtZ),
    ready
  );

  // FLAT MPC top face: broad soft 150deg studio light falloff from top-left to bottom-right
  // plus subtle directional tilt highlight on press (no deep concave dish!)
  let qFace = (p - topCenter) / max(topHalf, vec2f(1.0));
  let lightGrad = clamp(0.5 - (qFace.x * 0.28 + qFace.y * 0.52), 0.0, 1.0);
  let tiltShade = (qFace.x * tiltX + qFace.y * tiltY) * 0.035 * press;
  let topSheen = (lightGrad - 0.45) * mix(0.055, 0.040, dark) - tiltShade;

  var topRgb = faceBase + vec3f(topSheen);
  // hairline crisp specular catchlight along the upper & left edge (inset 0 1px 0 #fff feel)
  let rimBand = smoothstep(-1.15, -0.1, dTop) * (1.0 - smoothstep(0.05, 0.75, dTop));
  let topEdge = rimBand * max(0.0, -outTop.y * 0.85 - outTop.x * 0.28);
  let botTurn = rimBand * max(0.0, outTop.y * 0.85 + outTop.x * 0.22);
  let rimTint = mix(vec3f(1.0), vec3f(1.0, 0.88, 0.78), ready);
  topRgb += rimTint * topEdge * mix(0.22, 0.14, dark) * (1.0 - press * 0.55);
  topRgb *= 1.0 - botTurn * mix(0.06, 0.16, dark);

  // skirt lighting: slightly darker on bottom wall, lighter on left side wall
  let skirtSideLight = 1.0 + (-outBase.x * 0.08 - outBase.y * 0.12);
  let skirtRgb = skirtColor * skirtSideLight;

  var rgb = mix(topRgb, skirtRgb, onSkirt);

  // down in the hole the wall shades the face from the top and the left
  let wallTop = (1.0 - smoothstep(0.0, 5.5, p.y - capTopY)) * press * mix(0.36, 0.5, dark);
  let wallLeft = (1.0 - smoothstep(0.0, 3.5, p.x - (baseCenter.x - baseHalf.x))) * press * mix(0.2, 0.3, dark);
  let travelDim = mix(1.0, mix(0.92, 0.84, dark), press);
  rgb *= travelDim * (1.0 - wallTop) * (1.0 - wallLeft);

  // whisper-fine matte PBT grain matching the aluminum housing
  let px = floor(uv * uniforms.resolution);
  let grain = (hash21(px) - 0.5) * mix(0.011, 0.009, dark);
  rgb = clamp(rgb + vec3f(grain), vec3f(0.0), vec3f(1.0));

  let outA = capAlpha + ground * (1.0 - capAlpha);
  let groundPre = groundRgb * step(shadowAlpha, holeAlpha) * ground * (1.0 - capAlpha);
  let outRgb = select(vec3f(0.0), (rgb * capAlpha + groundPre) / outA, outA > 0.001);
  return vec4f(outRgb, outA);
}
`

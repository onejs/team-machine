// GPU WGSL shader for the live PiP paper-crumple effect (UI.ShaderEffect wrapping the card).
// Breaks the card's actual pixels into multi-scale Voronoi origami facets, deepens valley creases,
// catches studio ridge light, and collapses the outer rectangle silhouette into an organic paper wad.

export const PIP_CRUMPLE_WGSL = `
fn hash22(p: vec2f) -> vec2f {
  var p3 = fract(vec3f(p.x, p.y, p.x) * vec3f(0.1031, 0.1030, 0.0973));
  p3 += vec3f(dot(p3, p3.yzx + vec3f(33.33)));
  return fract((p3.xx + p3.yz) * p3.zy);
}

fn hash21(p: vec2f) -> f32 {
  var p3 = fract(vec3f(p.x, p.y, p.x) * 0.1031);
  p3 += dot(p3, p3.yzx + 33.33);
  return fract((p3.x + p3.y) * p3.z);
}

// xy: facet normal tilt (-1..1), z: crease proximity (0..1), w: facet elevation (0..1)
fn facet(p: vec2f, seed: f32) -> vec4f {
  let n = floor(p);
  let f = fract(p);
  let base = n + vec2f(seed * 13.7, seed * 7.3);
  var f1 = 8.0;
  var f2 = 8.0;
  var id = vec2f(0.0);
  for (var j = -1; j <= 1; j = j + 1) {
    for (var i = -1; i <= 1; i = i + 1) {
      let g = vec2f(f32(i), f32(j));
      let rnd = hash22(base + g);
      let r = g + 0.14 + 0.72 * rnd - f;
      let d = dot(r, r);
      if (d < f1) {
        f2 = f1;
        f1 = d;
        id = rnd;
      } else if (d < f2) {
        f2 = d;
      }
    }
  }
  let edgeDist = sqrt(f2) - sqrt(f1);
  let crease = 1.0 - smoothstep(0.0, 0.11, edgeDist);
  let tilt = hash22(id * 91.7 + seed) * 2.0 - 1.0;
  let elev = hash21(id * 47.3 + vec2f(seed * 1.7, seed * 3.1));
  return vec4f(tilt, crease, elev);
}

fn shade(uv: vec2f) -> vec4f {
  let rawCrumple = clamp(uniforms.crumple, 0.0, 1.0);
  if (rawCrumple <= 0.001) {
    return sample_content(uv);
  }
  // smooth S-curve onset so the very first paper facets emerge gently as you steer left
  let crumple = rawCrumple * rawCrumple * (3.0 - 2.0 * rawCrumple);

  let seed = uniforms.seed;
  let aspect = uniforms.resolution.y / max(uniforms.resolution.x, 1.0);
  // square Voronoi facets regardless of card aspect ratio
  let p = vec2f(uv.x, uv.y * aspect) * 3.8;
  let big = facet(p, seed);
  let small = facet(p * 2.4 + vec2f(4.2, 1.9), seed + 3.1);

  let tilt = big.xy + small.xy * 0.52;
  let crease = max(big.z, small.z * 0.68);
  let elev = big.w * 0.68 + small.w * 0.32;

  // organic jagged silhouette collapse: turns the sharp rounded rectangle into a crumpled polygon
  let centered = (uv - vec2f(0.5)) * 2.0;
  let radial = length(centered);
  let angle = atan2(centered.y, centered.x);
  let crinkle =
    (elev - 0.5) * 0.32 +
    sin(angle * 5.0 + seed * 1.9) * 0.075 +
    cos(angle * 9.0 - seed * 2.7) * 0.045;
  let collapseMaskT = smoothstep(0.22, 0.92, crumple);
  let polyRadius = mix(1.55, 0.86 + crinkle, collapseMaskT);
  let silhouetteAlpha = 1.0 - smoothstep(polyRadius - 0.045, polyRadius + 0.025, radial);
  if (silhouetteAlpha <= 0.002) {
    return vec4f(0.0);
  }

  // displace UVs per facet plane and pinch inward toward the center wad
  let fromCenter = uv - vec2f(0.5);
  let pinch = fromCenter * (crumple * crumple * 0.30);
  let facetShift = tilt * (0.024 * crumple);
  let sampleUv = clamp(uv + facetShift - pinch, vec2f(0.002), vec2f(0.998));
  let base = sample_content(sampleUv);
  let outA = base.a * silhouetteAlpha;
  if (outA <= 0.002) {
    return vec4f(0.0);
  }

  // crisp origami paper shading: strong directional key light, deep crease valleys, bright ridge catch
  let N = normalize(vec3f(-tilt * (1.15 * crumple), 1.0));
  let L = normalize(vec3f(-0.42, -0.62, 0.66));
  let H = normalize(L + vec3f(0.0, 0.0, 1.0));
  let ndotl = max(dot(N, L), 0.0);
  let diffuse = clamp(ndotl / L.z, 0.52, 1.24);
  let ridgeCatch = pow(max(dot(N, H), 0.0), 12.0) * (0.20 + crease * 0.26) * crumple;

  // preserve the card's actual UI colors & text while adding subtle paper-stock warmth + grain
  let grain = (hash21(floor(uv * uniforms.resolution * 0.5) + vec2f(seed)) - 0.5) * 0.045 * crumple;
  let paperStock = mix(vec3f(0.94, 0.93, 0.91), vec3f(0.32, 0.34, 0.39), uniforms.dark);
  let unpremul = base.rgb / max(base.a, 0.001);
  let paperRgb = mix(unpremul, paperStock, smoothstep(0.55, 1.0, crumple) * 0.34);

  let valleyAO = 1.0 - crease * 0.48 * crumple;
  let edgeVignette = 1.0 - smoothstep(0.38, 0.92, radial) * crumple * 0.26;
  var lit = paperRgb * diffuse * valleyAO * edgeVignette
    + vec3f(1.0, 0.99, 0.97) * ridgeCatch
    + vec3f(grain);
  lit = clamp(lit, vec3f(0.0), vec3f(1.0));

  return vec4f(lit * outA, outA);
}
`

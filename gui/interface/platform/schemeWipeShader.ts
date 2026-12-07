// look: target is dark, device scale, origin x and y (device px).
// front: ripple radius, reveal circle radius (device px), progress.
// distances below are in css px so the wipe reads the same at every scale.
const wipe = `
const TAU = 6.2831853;

struct Ripple {
  // signed css px from the ripple front, negative behind it
  x: f32,
  // surface slope along the radius, for refraction and lighting
  slope: f32,
  // how much the slope faces the light, from -1 to 1
  facing: f32,
  life: f32,
}

fn ripple_at(px: vec2f) -> Ripple {
  let toward = px - uniforms.look.zw;
  let x = (length(toward) - uniforms.front.x) / uniforms.look.y;
  let k = uniforms.front.z;
  let life = smoothstep(0.0, 0.05, k) * (1.0 - smoothstep(0.75, 1.0, k));
  // a swell riding the front, then rings that trail behind it and settle
  let swell = -2.0 * x / 196.0 * exp(-x * x / 196.0) * 9.0;
  let behind = max(-x, 0.0);
  let phase = behind / 58.0 * TAU;
  let rings = cos(phase) * TAU / 58.0 * exp(-behind / 85.0) * 5.5 * smoothstep(0.0, 18.0, behind);
  let radial = toward / max(length(toward), 1.0);
  let facing = dot(radial, normalize(vec2f(-0.55, -0.83)));
  return Ripple(x, (swell + rings) * life, facing, life);
}

// signed css px from the reveal circle, negative inside it (the new scheme)
fn reveal_at(px: vec2f) -> f32 {
  return (length(px - uniforms.look.zw) - uniforms.front.y) / uniforms.look.y;
}

fn over(top: vec4f, under: vec4f) -> vec4f {
  let a = top.a + under.a * (1.0 - top.a);
  return vec4f((top.rgb * top.a + under.rgb * under.a * (1.0 - top.a)) / max(a, 0.0001), a);
}

fn wipe_light(r: Ripple, c: f32) -> vec4f {
  let light = mix(vec3f(1.0, 0.97, 0.9), vec3f(0.78, 0.88, 1.0), uniforms.look.x);
  let shade = r.slope * r.facing;
  let swell = exp(-abs(r.x) / 22.0) * 0.12 * r.life;
  let highlight = clamp(max(shade, 0.0) * 0.55 + swell, 0.0, 1.0);
  let shadow = clamp(max(-shade, 0.0) * 0.4, 0.0, 1.0);
  let revealing = select(0.0, 1.0, uniforms.front.y > 0.0 && uniforms.front.z < 1.0);
  let rim = vec3f(
    exp(-pow((c - 1.8) / 2.4, 2.0)),
    exp(-pow(c / 2.4, 2.0)),
    exp(-pow((c + 1.8) / 2.4, 2.0)),
  ) * 0.9 * revealing;
  let glow = exp(-abs(c) / 16.0) * 0.3 * revealing;
  let lit = clamp(light * (highlight + glow) + rim * light, vec3f(0.0), vec3f(1.0));
  let a = max(max(lit.r, lit.g), lit.b);
  let dark = vec4f(0.0, 0.0, 0.0, shadow);
  return over(vec4f(select(vec3f(0.0), lit / max(a, 0.0001), a > 0.0), a), dark);
}
`

// web: the browser holds the old frame and clips the new one to the circle; this layer
// only lights the ripple and the circle's rim
export const schemeWipeLightSource = `${wipe}
fn shade(uv: vec2f) -> vec4f {
  let px = uv * uniforms.resolution;
  return wipe_light(ripple_at(px), reveal_at(px));
}
`

// native: the backdrop is the window as it looked before the change. the ripple bends it,
// and inside the circle it gives way to the live window in the new scheme.
export const schemeWipeBackdropSource = `${wipe}
fn shade(uv: vec2f) -> vec4f {
  let px = uv * uniforms.resolution;
  let r = ripple_at(px);
  let c = reveal_at(px);
  let radial = normalize(px - uniforms.look.zw + vec2f(0.0001));
  let bend = radial * r.slope * 7.0 * uniforms.look.y / uniforms.resolution;
  let old = vec4f(
    sample_backdrop(uv + bend * 1.25).r,
    sample_backdrop(uv + bend).g,
    sample_backdrop(uv + bend * 0.75).b,
    sample_backdrop(uv + bend).a * smoothstep(-0.75, 0.75, c),
  );
  let done = select(1.0, 0.0, uniforms.front.z >= 1.0);
  let lit = over(wipe_light(r, c), old);
  return vec4f(lit.rgb, lit.a * done);
}
`

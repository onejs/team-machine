// the HTML diff renderer and conformance scripts use these values without loading the theme.

/**
 * Transcript surfaces — the code plate, syntax colors, chips, activity rows.
 *
 * These came from `stageThemeVars()`, a plain object of CSS strings the old
 * WebView transcript injected into its HTML. The transcript is native now, but
 * that bag survived the port, so every native row styled itself with
 * `style={{ color: vars.stageMuted } as never}`: a second colour authority
 * beside this file, keyed off a `colorScheme` argument threaded down by hand.
 * As theme keys they are ordinary tokens (`color="tokKw"`), so light/dark,
 * the high-contrast variants, and the repo child themes all resolve them the
 * way they resolve everything else.
 *
 * Only genuinely transcript-specific colours live here. Two that were exactly
 * ramp steps in both schemes are gone, and their callers use the ramp directly:
 * muted text -> $color10, code comments -> $color9. (The light comment colour
 * moves 1/255, 109 -> 110: createV5Theme rounds 42.8% to 43%. It is text, and
 * $color9 is what the value always meant.)
 *
 * `stageBg` mirrors the CSS page background for transcript surfaces that only
 * accept resolved colors.
 *
 * Everything else is a MEASURED value off the reference PNG and is deliberately
 * NOT snapped to the nearest ramp step — light `stageText` #222222 sits 1 level
 * off $color11 and the code header #dfdfdf 3 off $color3, and those readings are
 * the point. Do not "tidy" them onto the ramp.
 */
export const stageDark = {
  stageBg: '#000000',
  stageText: '#e5e5e5',
  stageSubtle: '#d4d4d4',
  stageStrong: '#e5e5e5',
  bubbleBg: '#1e1e1e',
  stageRule: 'rgba(255,255,255,0.08)',
  // No dark reference capture exists to measure, so these keep the existing body
  // wash and raise the header by the same relative step the light scheme uses.
  // Replace with measured values if a dark reference ever lands.
  codeBg: 'rgba(255,255,255,0.045)',
  codeHeaderBg: 'rgba(255,255,255,0.075)',
  codeRule: 'rgba(255,255,255,0.12)',
  activityBg: 'rgba(255,255,255,0.03)',
  activityRule: 'rgba(255,255,255,0.07)',
  stageTileBg: 'rgba(255,255,255,0.06)',
  stageGlyphBg: 'rgba(255,255,255,0.08)',
  // inline code is the reference's violet-300 on a violet-400/12 wash, not a
  // blue chip: it has to read as code at 12px without becoming a link.
  fileChipBg: 'rgba(166,132,255,0.12)',
  fileChipText: '#c4b4ff',
  tokKw: '#c4b4ff',
  tokStr: '#00d492',
  tokNum: '#fbbf9c',
  tokType: '#7dd3fc',
  tokFn: '#7c86ff',
  tokLink: '#7c86ff',
  listMarker: '#a79dff',
  tokAdd: '#00d492',
  tokDel: '#ff6467',
  focusRing: 'rgba(255,255,255,0.22)',
  focusHalo: 'rgba(124,134,255,0.12)',
}

export const stageLight: typeof stageDark = {
  stageBg: '#ffffff',
  stageText: '#222222',
  stageSubtle: '#3f3f3f',
  stageStrong: '#222222',
  bubbleBg: '#dadada',
  stageRule: 'rgba(0,0,0,0.10)',
  // Measured off the reference's own code block rather than derived: its body fills
  // #e3e3e3, its header plate #dfdfdf, and a 1px #cacaca rule separates them
  // (scanned x=500..1180 down y=605..700, block spanning x=480..1216). The header is
  // DARKER than the body, which is the light scheme's way of raising a plate.
  //
  // The header read #e0e0e0 until 2026-08-16. That came from a capture taken at
  // --alpha 0.4, whose alpha division rounds every surface exactly one step light;
  // re-sampling the reference PNG itself at nine points across the header gives
  // 223,223,223 flat. Sample the reference directly for color, never a composited
  // capture of ours.
  codeBg: '#e3e3e3',
  codeHeaderBg: '#dfdfdf',
  codeRule: '#cacaca',
  activityBg: 'rgba(0,0,0,0.03)',
  activityRule: 'rgba(0,0,0,0.10)',
  stageTileBg: 'rgba(0,0,0,0.06)',
  stageGlyphBg: 'rgba(0,0,0,0.08)',
  fileChipBg: 'rgba(127,34,254,0.10)',
  fileChipText: '#7008e7',
  tokKw: '#7008e7',
  tokStr: '#009966',
  tokNum: '#b45309',
  tokType: '#0369a1',
  tokFn: '#4f39f6',
  // A list marker is the reference's one accent inside the prose, and it is a muted
  // violet rather than the saturated indigo the links and keywords use: rgb(107,98,173)
  // is the darkest pixel of BOTH the "2." and the "3." marker over a 237 page. #4f39f6
  // is ruled out outright — its blue channel is 246, above the page, so blending toward
  // it would push the marker's blue UP and the measurement shows it falling to 173. This
  // value is set to RENDER that observation rather than to be it: at #655caa we drew
  // rgb(100,93,165), so our own glyph reaches full coverage and the ink carries the residual.
  listMarker: '#6c61b2',
  tokLink: '#4f39f6',
  tokAdd: '#009966',
  tokDel: '#e7000b',
  focusRing: 'rgba(0,0,0,0.2)',
  focusHalo: 'rgba(79,57,246,0.08)',
}

// The HTML diff renderer (interface/tm/diffHtml.ts) emits a stylesheet into a
// WebView, so it needs these as literal strings where every native caller reads
// them as `$token`. It is the only reader; do not add another.
export const stageThemeValues = { light: stageLight, dark: stageDark }

// the HTML diff document and mobile runtime share these literal values.
export const STAGE_BODY_LIGHT = stageLight.stageBg
export const STAGE_BODY_DARK = stageDark.stageBg

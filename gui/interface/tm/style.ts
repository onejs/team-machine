import { createContext, useContext } from 'react'
import { IS_MACOS, IS_MOBILE, IS_WEB } from '~/features/tm/platform'

// a phone chat's text column, from the screen edge
export const CHAT_ROW_INSET = 18
// the transcript's type: a phone's sizes on a phone, a desktop app's on web, Mac and Linux.
// body is message text, label an event or notice line, detail the line under it.
export const CHAT_TEXT = IS_MOBILE
  ? { body: 17, bodyLineHeight: 22, label: 15, labelLineHeight: 20, detail: 13, detailLineHeight: 18 }
  : { body: 15, bodyLineHeight: 22.5, label: 13.5, labelLineHeight: 19, detail: 12.5, detailLineHeight: 17 }

// the composer and transcript share this reading width.
export const CONVERSATION_MAX_WIDTH = 736
// the column's own inset, so the composer's card edge and the transcript's text
// start in the same place.
export const CONVERSATION_GUTTER = 16
export const MAC_CHAT_CONTENT_INSET = 24
// appkit insets the bottom accessory inside the detail pane.
export const MAC_CHAT_ACCESSORY_INSET = 10
// the composer card's side inset, which the notices above it share
export const macComposerInset = (accessory: boolean) => MAC_CHAT_CONTENT_INSET - (accessory ? MAC_CHAT_ACCESSORY_INSET : 0)

// the host tints the window material behind transparent chrome. Measure the tint in a visible window, where it composites against the desktop.
export const APP_FROST: Record<'light' | 'dark', string> = {
  light: 'rgba(250,250,250,0.80)', // the reference's own light glass tint
  dark: 'rgba(13,13,13,0.80)', // $color2 dark
}

// the desktop composer. on the web its sides are the rails: the text and the toolbar's
// outer glyphs both start COMPOSER_TEXT_INSET in, and its controls are 28pt shapes 4 apart
// around a 16pt glyph, so the row hangs 6pt into the padding and the first glyph's box
// lands on the text column. the Mac keeps its compact row in the glass: 14pt text close
// over 20pt chips.
export const COMPOSER_RADIUS = 24
// a full-pixel outline stays visible on the dark stage.
export const COMPOSER_PILL_BORDER = 1
export const COMPOSER_TEXT_INSET = 16
export const COMPOSER_FONT_SIZE = IS_MACOS ? 14 : CHAT_TEXT.body
export const COMPOSER_LINE_HEIGHT = IS_MACOS ? 20 : 22
export const COMPOSER_TEXT_TOP = IS_MACOS ? 12 : COMPOSER_TEXT_INSET
export const COMPOSER_TOOLBAR_GAP = IS_MACOS ? 3 : 12
export const COMPOSER_CONTROL = 28
// a labelled control: as tall as the others on the web, a 20pt chip on the Mac
export const COMPOSER_PILL_HEIGHT = IS_MACOS ? 20 : COMPOSER_CONTROL
export const COMPOSER_CONTROL_GAP = 8
export const COMPOSER_GLYPH = IS_MACOS ? 13 : 16
// the model chip's plain text, a size up from the Mac's 12pt control labels
export const COMPOSER_CHIP_FONT_SIZE = IS_MACOS ? 13 : 14
export const COMPOSER_GLYPH_STROKE = 1.5
export const COMPOSER_TOOLBAR_INSET = IS_MACOS ? 14 : COMPOSER_TEXT_INSET - (COMPOSER_CONTROL - COMPOSER_GLYPH) / 2
export const COMPOSER_TOOLBAR_BOTTOM = IS_MACOS ? 8 : 12
export const COMPOSER_ACTIONS_ROW_HEIGHT = COMPOSER_CONTROL + COMPOSER_TOOLBAR_BOTTOM
// the composer at rest: its top inset, one text line, the gap and the control row
export const COMPOSER_RESTING_HEIGHT = COMPOSER_TEXT_TOP + COMPOSER_LINE_HEIGHT + COMPOSER_TOOLBAR_GAP + COMPOSER_ACTIONS_ROW_HEIGHT
export const COMPOSER_CLUSTER_INSET = 8

// ── translucent ink: fills, hairlines, washes ───────────────────────────────
//
// Alphas are quoted in DARK-mode terms at every call site, and light is derived,
// because the dark surfaces are the tuned ones. The two directions are not the
// same recipe: a plate needs the SAME alpha on a bright field (established light
// UI scales all land subtle ≈ 3-4%, hover ≈ 8%, selected ≈ 14%, which is where
// the dark ramp's white alphas already sit), while a 1px EDGE needs more ink to
// survive a bright surround. Hence one multiplier each.
//
// `wash` stops short of pure white/black so state plates read as tinted glass
// rather than paint — a fully opaque hover killed the desktop glass.
const HAIRLINE_LIGHT_SCALE = 1.35

type Ink = `rgba(${string})`

export function ink(scheme: ShadowScheme, alpha: number): Ink {
  return scheme === 'dark' ? `rgba(255,255,255,${alpha})` : `rgba(0,0,0,${alpha})`
}
export function hairline(scheme: ShadowScheme, alpha: number): Ink {
  return scheme === 'dark'
    ? `rgba(255,255,255,${alpha})`
    : `rgba(0,0,0,${Math.min(0.5, alpha * HAIRLINE_LIGHT_SCALE)})`
}
export function wash(scheme: ShadowScheme, alpha: number): Ink {
  return scheme === 'dark' ? `rgba(235,235,235,${alpha})` : `rgba(26,26,26,${alpha})`
}
// explicit white keeps the light composer distinct from the translucent stage.
export function composerFill(scheme: ShadowScheme): Ink | '#ffffff' {
  return scheme === 'dark' ? wash(scheme, 0.03) : '#ffffff'
}

export function sidebarHoverFill(scheme: ShadowScheme) {
  return scheme === 'dark' ? wash(scheme, 0.06) : wash(scheme, 0.05)
}
export function sidebarPressFill(scheme: ShadowScheme) {
  return scheme === 'dark' ? wash(scheme, 0.16) : wash(scheme, 0.1)
}

// shadow geometry needs a complete CSS value. Pass the active scheme so the React Compiler can invalidate it when the color scheme changes.
export type ShadowScheme = 'light' | 'dark'

export const ShadowSchemeContext = createContext<ShadowScheme>('light')

/**
 * The active scheme, for every getter below. Call it in any component that paints one
 * of these values and pass the result down.
 */
export function useShadowScheme(): ShadowScheme {
  return useContext(ShadowSchemeContext)
}

// The composer pill floats over the end of the transcript, and the reference lifts
// it off the page. Measured off its own light screenshot rather than picked from
// the ramp: on a 235 plane the page reads 229 just above the pill and 216 four
// pixels below it, fading back to 235 by roughly 30px down — so a soft shadow
// offset downward, peaking near 8% black.
//
// ONE layer: this is a very wide element (~1100px), so a second wide-blur layer
// would be paid on every transcript scroll frame for no visible gain at this weight.
const COMPOSER_PILL: Record<ShadowScheme, string> = {
  light: '0 0 0 0.5px rgba(128,128,128,0.3), 0 4px 10px -5px rgba(15,18,28,0.1)',
  // No dark reference capture exists to measure. A near-black drop on the dark
  // page would barely register, so this keeps the same geometry at the depth the
  // other dark surfaces use.
  dark: '0 0 0 0.5px rgba(128,128,128,0.3), 0 4px 10px -5px rgba(0,0,0,0.4)',
}
export function composerPillShadow(scheme: ShadowScheme) {
  return COMPOSER_PILL[scheme]
}
// frosted, so the transcript scrolling under a composer or its notices stays behind the text
export function composerSurface(scheme: ShadowScheme) {
  return scheme === 'dark' ? 'color-mix(in srgb, var(--color3) 80%, transparent)' : 'rgba(255, 255, 255, 0.8)'
}

// the info chip's marks set in SF Rounded where the platform has it. the app engine's
// text catalog reads only a bare family, and a browser without ui-rounded needs the list
export const META_FONT = IS_WEB ? 'ui-rounded, -apple-system, system-ui, sans-serif' : 'ui-rounded'

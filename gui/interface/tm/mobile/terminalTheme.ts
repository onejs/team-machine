// one source of truth for the mobile terminal's colors, keyed off the system
// color scheme so the terminal follows light/dark like the rest of the app.
// consumed by TerminalScreen (Ghostty surface + chrome) and the overview's
// terminal panes.
//
// the `ansi` palette is the 16 ANSI colors handed to Ghostty.
// dark uses the standard xterm palette (agents render for a dark terminal); light
// remaps the would-be-invisible colors (white/bright-white → dark) so agent output
// stays readable on a light background.

import { useMemo } from 'react'
import { useAppSkinGround } from '~/interface/skins/skinPref'
import { resolveThemeCssVars, useAppThemeId, useCustomTheme } from '~/theme/tintThemes'
import { useShadowScheme } from '../style'

export type TermScheme = 'light' | 'dark'

// a concrete CSS color can be passed to the renderer and Ghostty.
export type CssColor = `#${string}` | `rgba(${string})` | `rgb(${string})`

export type TerminalTheme = {
  scheme: TermScheme
  // the Ghostty surface
  bg: CssColor
  fg: CssColor
  cursor: CssColor
  ansi: CssColor[] // 16 colors
  keyboardAppearance: TermScheme
  // chrome around the terminal (header, mode toggle, toolbar, composer)
  headerBg: CssColor
  surfaceBg: CssColor
  border: CssColor
  overlayScrim: CssColor
  keyBg: CssColor
  keyBgPress: CssColor
  keyFg: CssColor
  keyFgDim: CssColor
  composerBg: CssColor
  placeholder: CssColor
  text: CssColor
  textDim: CssColor
  accent: CssColor
  danger: CssColor
}

// standard xterm palette — agents assume a dark terminal, so dark is the native fit.
const ANSI_DARK: CssColor[] = [
  '#000000', '#cd3131', '#0dbc79', '#e5e510', '#2472c8', '#bc3fbc', '#11a8cd', '#e5e5e5',
  '#666666', '#f14c4c', '#23d18b', '#f5f543', '#3b8eea', '#d670d6', '#29b8db', '#ffffff',
]

// github-light-ish palette: every color is dark enough to read on a light bg.
// white (7) → gray and bright-white (15) → near-black so "white" agent text stays visible.
const ANSI_LIGHT: CssColor[] = [
  '#24292f', '#cf222e', '#116329', '#7d4e00', '#0969da', '#8250df', '#1b7c83', '#6e7781',
  '#57606a', '#a40e26', '#1a7f37', '#633c01', '#218bff', '#a475f9', '#3192aa', '#24292f',
]

const DARK: TerminalTheme = {
  scheme: 'dark',
  bg: '#0b0c0e',
  fg: '#e4e4e7',
  cursor: '#e4e4e7',
  ansi: ANSI_DARK,
  keyboardAppearance: 'dark',
  headerBg: '#0b0c0e',
  surfaceBg: '#0b0c0e',
  border: 'rgba(255,255,255,0.08)',
  overlayScrim: 'rgba(11,12,14,0.74)',
  keyBg: '#1a1a1d',
  keyBgPress: '#2a2a2e',
  keyFg: '#e4e4e7',
  keyFgDim: '#a1a1aa',
  composerBg: '#1a1a1d',
  placeholder: '#71717a',
  text: '#f4f4f5',
  textDim: '#a1a1aa',
  accent: '#60a5fa',
  danger: '#f87171',
}

const LIGHT: TerminalTheme = {
  scheme: 'light',
  bg: '#ffffff',
  fg: '#24292f',
  cursor: '#0969da',
  ansi: ANSI_LIGHT,
  keyboardAppearance: 'light',
  headerBg: '#ffffff',
  surfaceBg: '#ffffff',
  border: 'rgba(0,0,0,0.10)',
  overlayScrim: 'rgba(255,255,255,0.78)',
  keyBg: '#f1f1f3',
  keyBgPress: '#e4e4e7',
  keyFg: '#27272a',
  keyFgDim: '#52525b',
  composerBg: '#f1f1f3',
  placeholder: '#9ca3af',
  text: '#18181b',
  textDim: '#52525b',
  accent: '#2563eb',
  danger: '#dc2626',
}

function hslToHex(h: number, sPct: number, lPct: number): `#${string}` {
  const s = sPct / 100
  const l = lPct / 100
  const c = (1 - Math.abs(2 * l - 1)) * s
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1))
  const m = l - c / 2
  const [r, g, b] =
    h < 60 ? [c, x, 0]
      : h < 120 ? [x, c, 0]
        : h < 180 ? [0, c, x]
          : h < 240 ? [0, x, c]
            : h < 300 ? [x, 0, c]
              : [c, 0, x]
  const hex = (v: number) => Math.round((v + m) * 255).toString(16).padStart(2, '0')
  return `#${hex(r)}${hex(g)}${hex(b)}`
}

function cssColorToHex(raw: string | null | undefined): `#${string}` | undefined {
  if (!raw) return undefined
  const trimmed = raw.trim()
  if (/^#[0-9a-fA-F]{6}$/.test(trimmed)) return trimmed.toLowerCase() as `#${string}`
  if (/^#[0-9a-fA-F]{3}$/.test(trimmed)) {
    return `#${trimmed[1]}${trimmed[1]}${trimmed[2]}${trimmed[2]}${trimmed[3]}${trimmed[3]}`.toLowerCase() as `#${string}`
  }
  const hsl = /^hsla?\(\s*([\d.]+)\s*,\s*([\d.]+)%\s*,\s*([\d.]+)%/i.exec(trimmed)
  if (hsl) return hslToHex(Number(hsl[1]), Number(hsl[2]), Number(hsl[3]))
  return undefined
}

// accepts the RN ColorSchemeName (`'light' | 'dark' | null | undefined`) directly.
export function getTerminalTheme(scheme: string | null | undefined, backgroundHex?: `#${string}`): TerminalTheme {
  const base = scheme === 'dark' ? DARK : LIGHT
  if (!backgroundHex || backgroundHex === base.bg) return base
  return { ...base, bg: backgroundHex, surfaceBg: backgroundHex, headerBg: backgroundHex }
}

// matches the terminal surface to the active app theme or skin ground.
export function useTerminalTheme(): TerminalTheme {
  const scheme = useShadowScheme()
  const themeId = useAppThemeId()
  const custom = useCustomTheme()
  const skinGround = useAppSkinGround(scheme)
  return useMemo(() => {
    const vars = resolveThemeCssVars(themeId, scheme, custom)
    const bgHex = cssColorToHex(skinGround) ?? cssColorToHex(vars?.['--workspaceBg'])
    return getTerminalTheme(scheme, bgHex)
  }, [custom, scheme, skinGround, themeId])
}

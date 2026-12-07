import { uiState } from '~/interface/tm/uiState'
import { defaultThemeVars } from './defaultThemeVars'

export type BuiltInThemeId =
  | 'default'
  | 'paper'
  | 'slate'
  | 'nord'
  | 'rose-pine'
  | 'tokyo-night'
  | 'gruvbox'
  | 'forest'

export type AppThemeId = BuiltInThemeId | 'custom'

export type CustomThemeSpec = {
  name: string
  /** Optional base scheme hint from imported VS Code theme. */
  scheme?: 'light' | 'dark'
  /** Primary surface hue (0-360) and tint saturation (0-38). */
  hue: number
  saturation: number
  /** Optional explicit background hex (e.g. from VS Code editor.background). */
  background?: string
  /** Optional explicit sidebar hex (e.g. from VS Code sideBar.background). */
  sidebar?: string
  /** Optional explicit foreground hex (e.g. from VS Code editor.foreground). */
  foreground?: string
  /** Optional accent hex (e.g. from VS Code button.background or focusBorder). */
  accent?: string
}

export type ThemePreset = {
  id: BuiltInThemeId
  name: string
  description: string
  hue: number
  saturation: number
  accentLight: string
  accentDark: string
  swatch: string
}

export const THEME_PRESETS: readonly ThemePreset[] = [
  {
    id: 'default',
    name: 'Neutral',
    description: 'Pure monochrome surfaces and crisp contrast',
    hue: 0,
    saturation: 0,
    accentLight: 'hsla(0, 0%, 9%, 1)',
    accentDark: 'hsla(0, 0%, 90%, 1)',
    swatch: '#71717a',
  },
  {
    id: 'paper',
    name: 'Warm Paper',
    description: 'Warm stone light mode and charcoal espresso dark mode',
    hue: 34,
    saturation: 14,
    accentLight: 'hsl(24, 52%, 30%)',
    accentDark: 'hsl(32, 62%, 72%)',
    swatch: '#c4956a',
  },
  {
    id: 'slate',
    name: 'Slate',
    description: 'Cool graphite surfaces with restrained steel blue accent',
    hue: 220,
    saturation: 14,
    accentLight: 'hsl(218, 56%, 40%)',
    accentDark: 'hsl(214, 78%, 70%)',
    swatch: '#64748b',
  },
  {
    id: 'nord',
    name: 'Nord',
    description: 'Arctic blue-slate palette with crisp frost accents',
    hue: 220,
    saturation: 22,
    accentLight: 'hsl(213, 44%, 42%)',
    accentDark: 'hsl(193, 48%, 68%)',
    swatch: '#88c0d0',
  },
  {
    id: 'rose-pine',
    name: 'Rosé Pine',
    description: 'Soft dawn and deep pine surfaces with muted rose emphasis',
    hue: 252,
    saturation: 20,
    accentLight: 'hsl(343, 46%, 44%)',
    accentDark: 'hsl(2, 65%, 78%)',
    swatch: '#ebbcba',
  },
  {
    id: 'tokyo-night',
    name: 'Tokyo Night',
    description: 'Deep indigo-night surfaces with luminous periwinkle highlights',
    hue: 232,
    saturation: 28,
    accentLight: 'hsl(224, 64%, 48%)',
    accentDark: 'hsl(220, 88%, 74%)',
    swatch: '#7aa2f7',
  },
  {
    id: 'gruvbox',
    name: 'Gruvbox',
    description: 'Retro warm umber grounds with calm amber accents',
    hue: 32,
    saturation: 18,
    accentLight: 'hsl(26, 72%, 38%)',
    accentDark: 'hsl(40, 84%, 64%)',
    swatch: '#d79921',
  },
  {
    id: 'forest',
    name: 'Everforest',
    description: 'Calm sage-moss surfaces tuned for long reading sessions',
    hue: 152,
    saturation: 16,
    accentLight: 'hsl(148, 42%, 34%)',
    accentDark: 'hsl(120, 38%, 68%)',
    swatch: '#83c092',
  },
]

const VALID_IDS = new Set<string>([...THEME_PRESETS.map((preset) => preset.id), 'custom'])

const isThemeId = (value: unknown): value is AppThemeId =>
  typeof value === 'string' && VALID_IDS.has(value)

const isCustomTheme = (value: unknown): value is CustomThemeSpec | null => {
  if (value === null) return true
  if (!value || typeof value !== 'object') return false
  const rec = value as Record<string, unknown>
  return (
    typeof rec.name === 'string' &&
    typeof rec.hue === 'number' &&
    Number.isFinite(rec.hue) &&
    typeof rec.saturation === 'number' &&
    Number.isFinite(rec.saturation)
  )
}

const appThemeIdState = uiState<AppThemeId>('appTintThemeId', 'default', isThemeId)
const customThemeState = uiState<CustomThemeSpec | null>('appCustomTintTheme', null, isCustomTheme)

export function useAppThemeId(): AppThemeId {
  return appThemeIdState.use()
}

export function setAppThemeId(id: AppThemeId) {
  appThemeIdState.set(id)
}

export function useCustomTheme(): CustomThemeSpec | null {
  return customThemeState.use()
}

export function setCustomTheme(spec: CustomThemeSpec | null) {
  customThemeState.set(spec)
  if (spec) appThemeIdState.set('custom')
  else if (appThemeIdState.get() === 'custom') appThemeIdState.set('default')
}

function clamp(value: number, min: number, max: number) {
  return Math.min(max, Math.max(min, value))
}

function parseHexColor(raw: unknown): [number, number, number] | null {
  if (typeof raw !== 'string') return null
  const hex = raw.trim().replace(/^#/, '')
  if (hex.length === 3 || hex.length === 4) {
    const r = Number.parseInt(hex[0] + hex[0], 16)
    const g = Number.parseInt(hex[1] + hex[1], 16)
    const b = Number.parseInt(hex[2] + hex[2], 16)
    return Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b) ? null : [r, g, b]
  }
  if (hex.length === 6 || hex.length === 8) {
    const r = Number.parseInt(hex.slice(0, 2), 16)
    const g = Number.parseInt(hex.slice(2, 4), 16)
    const b = Number.parseInt(hex.slice(4, 6), 16)
    return Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b) ? null : [r, g, b]
  }
  return null
}

function rgbToHsl(r: number, g: number, b: number): [number, number, number] {
  const rn = r / 255
  const gn = g / 255
  const bn = b / 255
  const max = Math.max(rn, gn, bn)
  const min = Math.min(rn, gn, bn)
  const l = (max + min) / 2
  const d = max - min
  if (d === 0) return [0, 0, Math.round(l * 100)]
  const s = d / (1 - Math.abs(2 * l - 1))
  let h = 0
  if (max === rn) h = ((gn - bn) / d) % 6
  else if (max === gn) h = (bn - rn) / d + 2
  else h = (rn - gn) / d + 4
  h = Math.round(h * 60)
  if (h < 0) h += 360
  return [h, Math.round(s * 100), Math.round(l * 100)]
}

function toOpaqueHex(rgb: [number, number, number]): string {
  return `#${rgb.map((channel) => clamp(Math.round(channel), 0, 255).toString(16).padStart(2, '0')).join('')}`
}

function normalizeOpaqueHex(raw: unknown): string | undefined {
  const rgb = parseHexColor(raw)
  return rgb ? toOpaqueHex(rgb) : undefined
}

// string-aware JSONC -> JSON scanner: strips // and /* */ comments and trailing
// commas outside string literals without corrupting strings containing // or ,}
function stripJsonc(source: string): string {
  let out = ''
  let inString = false
  let escaped = false
  let i = 0
  while (i < source.length) {
    const ch = source[i]
    const next = source[i + 1]
    if (inString) {
      out += ch
      if (escaped) escaped = false
      else if (ch === '\\') escaped = true
      else if (ch === '"') inString = false
      i += 1
      continue
    }
    if (ch === '"') {
      inString = true
      out += ch
      i += 1
      continue
    }
    if (ch === '/' && next === '/') {
      i += 2
      while (i < source.length && source[i] !== '\n') i += 1
      continue
    }
    if (ch === '/' && next === '*') {
      i += 2
      while (i + 1 < source.length && !(source[i] === '*' && source[i + 1] === '/')) i += 1
      i = Math.min(source.length, i + 2)
      continue
    }
    out += ch
    i += 1
  }
  // strip trailing commas before } or ] outside strings
  let finalOut = ''
  inString = false
  escaped = false
  for (let j = 0; j < out.length; j += 1) {
    const ch = out[j]
    if (inString) {
      finalOut += ch
      if (escaped) escaped = false
      else if (ch === '\\') escaped = true
      else if (ch === '"') inString = false
      continue
    }
    if (ch === '"') {
      inString = true
      finalOut += ch
      continue
    }
    if (ch === ',') {
      let k = j + 1
      while (k < out.length && /\s/.test(out[k])) k += 1
      if (out[k] === '}' || out[k] === ']') continue
    }
    finalOut += ch
  }
  return finalOut.trim()
}

export function parseVscodeThemeJson(source: string): CustomThemeSpec | { error: string } {
  const cleaned = stripJsonc(source)
  let parsed: unknown
  try {
    parsed = JSON.parse(cleaned)
  } catch {
    return { error: 'Could not parse JSON. Paste a valid VS Code theme JSON.' }
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return { error: 'Theme must be a JSON object.' }
  }
  const obj = parsed as Record<string, unknown>
  const colors = (obj.colors && typeof obj.colors === 'object' ? obj.colors : {}) as Record<string, unknown>
  const bgRaw =
    colors['editor.background'] ??
    colors['workbench.background'] ??
    colors['panel.background']
  const sidebarRaw = colors['sideBar.background']
  const fgRaw = colors['editor.foreground'] ?? colors['foreground']
  const accentRaw =
    colors['button.background'] ??
    colors['activityBarBadge.background'] ??
    colors['focusBorder'] ??
    colors['textLink.foreground']

  const bgRgb = parseHexColor(bgRaw)
  const accentRgb = parseHexColor(accentRaw)
  if (!bgRgb && !accentRgb) {
    return { error: 'No recognizable VS Code theme colors found (expected colors["editor.background"]).' }
  }

  const [bgH, bgS, bgL] = bgRgb ? rgbToHsl(...bgRgb) : [220, 14, 10]
  const detectedScheme: 'light' | 'dark' =
    obj.type === 'light' || obj.type === 'dark'
      ? obj.type
      : bgL >= 52
        ? 'light'
        : 'dark'

  const name =
    typeof obj.name === 'string' && obj.name.trim()
      ? obj.name.trim()
      : 'Imported VS Code Theme'

  return {
    name,
    scheme: detectedScheme,
    hue: bgH,
    saturation: clamp(Math.round(bgS * 0.65), 0, 38),
    background: bgRgb ? toOpaqueHex(bgRgb) : undefined,
    sidebar: normalizeOpaqueHex(sidebarRaw),
    foreground: normalizeOpaqueHex(fgRaw),
    accent: accentRgb ? toOpaqueHex(accentRgb) : undefined,
  }
}

function buildRampVars(
  hue: number,
  saturation: number,
  scheme: 'light' | 'dark',
  overrides?: {
    background?: string
    sidebar?: string
    foreground?: string
    accent?: string
  },
): Record<string, string> {
  const h = Math.round(((hue % 360) + 360) % 360)
  const s = clamp(Math.round(saturation), 0, 38)
  const textS = Math.min(s, 14)

  const lightSteps = [96, 93, 90, 86, 80, 73, 65, 55, 45, 34, 16, 7]
  const darkSteps = [5, 8, 11, 14, 18, 23, 30, 40, 52, 66, 89, 98]
  const steps = scheme === 'dark' ? darkSteps : lightSteps

  const vars: Record<string, string> = {}
  steps.forEach((l, index) => {
    const step = index + 1
    const stepS = step >= 10 ? textS : s
    vars[`--color${step}`] = `hsl(${h}, ${stepS}%, ${l}%)`
  })

  const pageBg = overrides?.background ?? vars['--color1']
  const sidebarBg = overrides?.sidebar ?? vars['--color2']
  vars['--color1'] = pageBg
  if (overrides?.foreground) vars['--color12'] = overrides.foreground
  vars['--color'] = vars['--color12']!
  vars['--pageBg'] = pageBg
  vars['--background'] = pageBg
  vars['--workspaceBg'] = pageBg
  vars['--sidebarBg'] = sidebarBg
  vars['--headerBg'] = pageBg

  if (overrides?.accent) {
    vars['--accent9'] = overrides.accent
    vars['--accent10'] = overrides.accent
  }

  return vars
}

export function resolveThemeCssVars(
  themeId: AppThemeId,
  scheme: 'light' | 'dark',
  custom: CustomThemeSpec | null,
): Record<string, string> | undefined {
  if (themeId === 'default') return defaultThemeVars(scheme)
  if (themeId === 'custom' && custom) {
    const matchScheme = !custom.scheme || custom.scheme === scheme
    return buildRampVars(custom.hue, custom.saturation, scheme, {
      background: matchScheme ? normalizeOpaqueHex(custom.background) : undefined,
      sidebar: matchScheme ? normalizeOpaqueHex(custom.sidebar) : undefined,
      foreground: matchScheme ? normalizeOpaqueHex(custom.foreground) : undefined,
      accent: matchScheme ? normalizeOpaqueHex(custom.accent) : undefined,
    })
  }
  const preset = THEME_PRESETS.find((entry) => entry.id === themeId)
  if (!preset) return defaultThemeVars(scheme)
  return buildRampVars(preset.hue, preset.saturation, scheme, {
    accent: scheme === 'dark' ? preset.accentDark : preset.accentLight,
  })
}

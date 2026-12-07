import { uiState } from './uiState'

export type MacDensity = 'comfortable' | 'compact'

const densityState = uiState<MacDensity>(
  'macDensity',
  'comfortable',
  (stored): stored is MacDensity => stored === 'comfortable' || stored === 'compact',
)

const translucencyState = uiState<boolean>(
  'macWindowTranslucency',
  true,
  (stored): stored is boolean => typeof stored === 'boolean',
)

const shortcutOverridesState = uiState<Record<string, string>>(
  'macShortcutOverrides',
  {},
  (stored): stored is Record<string, string> =>
    !!stored && typeof stored === 'object' && !Array.isArray(stored),
)

export const useMacDensity = densityState.use
export const setMacDensity = densityState.set

export const useMacWindowTranslucency = translucencyState.use
export const setMacWindowTranslucency = translucencyState.set

export const useMacShortcutOverrides = shortcutOverridesState.use
export const setMacShortcutOverride = (id: string, shortcut: string | undefined) => {
  const next = { ...shortcutOverridesState.get() }
  if (shortcut === undefined) delete next[id]
  else next[id] = shortcut
  shortcutOverridesState.set(next)
}
export const resetMacShortcutOverrides = () => shortcutOverridesState.set({})

export function formatShortcutGlyphs(shortcut: string): string {
  if (!shortcut) return ''
  // already rendered with mac glyphs (legacy stored values)
  if (/[⌘⌥⌃⇧]/.test(shortcut) && !shortcut.includes('+')) return shortcut
  const parts = shortcut.split('+').filter(Boolean)
  if (!parts.length) return ''
  const key = parts[parts.length - 1]!
  const mods = new Set(parts.slice(0, -1).map((part) => part.toLowerCase()))
  const prefix = [
    mods.has('ctrl') || mods.has('control') ? '⌃' : '',
    mods.has('alt') || mods.has('option') ? '⌥' : '',
    mods.has('shift') ? '⇧' : '',
    mods.has('mod') || mods.has('cmd') || mods.has('meta') ? '⌘' : '',
  ].join('')
  const label = key.length === 1 ? key.toUpperCase() : key
  return prefix + label
}

export function normalizeShortcutBinding(shortcut: string): string {
  if (!shortcut) return ''
  if (shortcut.includes('+')) return shortcut
  const mods: string[] = []
  let rest = shortcut
  if (rest.includes('⌃')) { mods.push('Ctrl'); rest = rest.replaceAll('⌃', '') }
  if (rest.includes('⌥')) { mods.push('Alt'); rest = rest.replaceAll('⌥', '') }
  if (rest.includes('⇧')) { mods.push('Shift'); rest = rest.replaceAll('⇧', '') }
  if (rest.includes('⌘')) { mods.push('Mod'); rest = rest.replaceAll('⌘', '') }
  if (!mods.length || !rest) return ''
  return [...mods, rest].join('+')
}

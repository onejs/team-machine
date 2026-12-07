import { Android } from 'one/android'

// android's default theme is material's: the ramp reads the system's color roles, from the
// wallpaper where the device offers dynamic color. the color roles follow the scheme the
// device reports, so the appearance recomputes them when it flips.
export function defaultThemeVars(_scheme: 'light' | 'dark'): Record<string, string> {
  const m = Android.Color.dynamic
  const surface = m.surface
  return {
    '--color1': surface,
    '--color2': m.surfaceContainer,
    '--color3': m.surfaceContainerHigh,
    '--color4': m.surfaceContainerHighest,
    '--color5': m.outlineVariant,
    '--color6': m.outlineVariant,
    '--color7': m.outlineVariant,
    '--color8': m.outline,
    '--color9': m.outline,
    '--color10': m.onSurfaceVariant,
    '--color11': m.onSurfaceVariant,
    '--color12': m.onSurface,
    '--pageBg': surface,
    '--background': surface,
    '--workspaceBg': surface,
    '--sidebarBg': m.surfaceContainer,
    '--headerBg': surface,
    '--accent3': m.secondaryContainer,
    '--accent4': m.secondaryContainer,
    '--accent9': m.primary,
    '--accent10': m.primary,
  }
}

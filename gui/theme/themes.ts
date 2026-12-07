/**
 * brand themes — the one place to rebrand the whole app.
 *
 * accent = the INVERSE of the surface, not a hue. light mode fills go near-black
 * with white text; dark mode fills go near-white with black text. there is no
 * brand color: emphasis is carried by contrast alone, and $green/$red stay
 * semantic. child color themes use the generated subtle ramps.
 *
 * ramp contract, unchanged from the old violet ramp: 1-8 are accent SURFACES
 * (ascending strength), 9 is the solid fill, 10 is its pressed/hover partner,
 * and 11/12 are the FOREGROUND ON that fill. Because the ramp now inverts per
 * scheme, 11/12 are only legible on an accent fill — never use them as
 * standalone text on a neutral surface (use $color11/$color12 for that).
 */
import { generatedThemes } from './generatedThemes'
import { stageDark, stageLight } from './stageTokens'

// see palettes.ts for the inputs and generatedThemes.ts for the resolved themes.

type Scheme = 'light' | 'dark'

const highContrastRootOverrides = {
  light: {
    color8: 'hsla(0, 0%, 43.0%, 1)',
    color9: 'hsla(0, 0%, 33.0%, 1)',
    color10: 'hsla(0, 0%, 25.0%, 1)',
    color11: 'hsla(0, 0%, 10.0%, 1)',
    color12: 'hsla(0, 0%, 3.0%, 1)',
    color: 'hsla(0, 0%, 10.0%, 1)',
  },
  dark: {
    color8: 'hsla(0, 0%, 58.0%, 1)',
    color9: 'hsla(0, 0%, 70.0%, 1)',
    color10: 'hsla(0, 0%, 82.0%, 1)',
    color11: 'hsla(0, 0%, 94.0%, 1)',
    color12: 'hsla(0, 0%, 100%, 1)',
    color: 'hsla(0, 0%, 100%, 1)',
  },
}

// Generic over the theme VALUE type, not pinned to GeneratedTheme. Pinning it
// meant the returned `Record<string, GeneratedTheme>` widened every theme back
// to the generated shape, so any key added downstream (the stage tokens below)
// vanished from the config type and `color="stageMuted"` would not typecheck.
function withHighContrastThemes<T extends Record<string, object>>(source: T) {
  const next: Record<string, object> = { ...source }

  for (const [name, theme] of Object.entries(source)) {
    const scheme: Scheme | null =
      name.startsWith('light_')
        ? 'light'
        : name.startsWith('dark_')
          ? 'dark'
          : null
    if (!scheme) continue

    const highContrastName = `${scheme}_highContrast${name.slice(scheme.length)}`
    next[highContrastName] = { ...theme }
  }

  return next as T & Record<`${Scheme}_highContrast${string}`, T[keyof T]>
}

// stage keys exist on each theme so color props can use them regardless of the active theme.
const withStage = Object.fromEntries(
  Object.entries(generatedThemes).map(([name, theme]) => [
    name,
    {
      ...theme,
      ...(name.startsWith('dark') ? stageDark : stageLight),
      // the mobile light content plane is white; dark lifts a clean shade off pure black.
      pipBg: name.startsWith('dark') ? 'hsla(0, 0%, 13%, 1)' : '#ffffff',
    },
  ])
) as { [K in keyof typeof generatedThemes]: (typeof generatedThemes)[K] & typeof stageDark & { pipBg: string } }

export const appThemes = {
  light: withStage.light,
  dark: withStage.dark,
  light_highContrast: { ...withStage.light, ...highContrastRootOverrides.light },
  dark_highContrast: { ...withStage.dark, ...highContrastRootOverrides.dark },
}

const builtThemes = { ...withHighContrastThemes(withStage), ...appThemes }

export type Themes = typeof builtThemes

// use the emitted stylesheet when the production build supplies theme colors in CSS.
export const themes =
  process.env.TAMAGUI_DID_OUTPUT_CSS &&
  process.env.TAMAGUI_ENVIRONMENT === 'client' &&
  process.env.TAMAGUI_TARGET === 'web' &&
  process.env.NODE_ENV === 'production'
    ? ({} as never)
    : builtThemes

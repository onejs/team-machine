// chromium rounds subpixel borders up to 1 css px, so web light-mode low ramp
// steps need gentler contrast to match ios 0.33-0.5pt hairline weight.
export function defaultThemeVars(scheme: 'light' | 'dark'): Record<string, string> | undefined {
  if (scheme !== 'light') return undefined
  return {
    '--color2': 'hsla(0, 0%, 96.5%, 1)',
    '--color3': 'hsla(0, 0%, 94.5%, 1)',
    '--color4': 'hsla(0, 0%, 92%, 1)',
    '--color5': 'hsla(0, 0%, 88%, 1)',
    '--color6': 'hsla(0, 0%, 83%, 1)',
    '--color7': 'hsla(0, 0%, 76%, 1)',
  }
}

// palette inputs for the generated v5 themes.
//
// these are the AUTHORED values. theme/generatedThemes.ts holds what
// createV5Theme resolved them into, frozen, because v3 removed the dynamic
// generator. change a value here and rerun scripts/generate-v5-themes.ts.

// the neutral ramps use perceptually even steps with anchors for the actual stage, sidebar, and text colors.
const lightPalette = [
  'hsla(0, 0%, 92.2%, 1)',
  'hsla(0, 0%, 89.0%, 1)',
  'hsla(0, 0%, 88.6%, 1)',
  'hsla(0, 0%, 84.7%, 1)',
  'hsla(0, 0%, 77.3%, 1)',
  'hsla(0, 0%, 73.0%, 1)',
  'hsla(0, 0%, 64.0%, 1)',
  'hsla(0, 0%, 53.0%, 1)',
  'hsla(0, 0%, 42.8%, 1)',
  'hsla(0, 0%, 32.2%, 1)',
  'hsla(0, 0%, 13.1%, 1)',
  'hsla(0, 0%, 4.0%, 1)',
]

// neutral base — dark mode.
const darkPalette = [
  // transcript grounds use stageBg and follow the page independently of this ramp.
  'hsla(0, 0%, 2.4%, 1)',
  'hsla(0, 0%, 5.1%, 1)',
  'hsla(0, 0%, 6.3%, 1)',
  'hsla(0, 0%, 8.6%, 1)',
  'hsla(0, 0%, 11.8%, 1)',
  'hsla(0, 0%, 17.0%, 1)',
  'hsla(0, 0%, 24.0%, 1)',
  'hsla(0, 0%, 34.0%, 1)',
  'hsla(0, 0%, 45.2%, 1)',
  'hsla(0, 0%, 63.0%, 1)',
  'hsla(0, 0%, 89.8%, 1)',
  'hsla(0, 0%, 100%, 1)',
]

// accent — light mode. inverse of the light surface, so 9 lands near-black and
// the on-fill text (11/12) is white. achromatic like the neutrals: there is no
// brand color. 9/11 are the primary-button plate and its label.
const accentLight = {
  accent1: 'hsla(0, 0%, 93.0%, 1)',
  accent2: 'hsla(0, 0%, 85.0%, 1)',
  accent3: 'hsla(0, 0%, 73.0%, 1)',
  accent4: 'hsla(0, 0%, 61.0%, 1)',
  accent5: 'hsla(0, 0%, 49.0%, 1)',
  accent6: 'hsla(0, 0%, 39.0%, 1)',
  accent7: 'hsla(0, 0%, 31.0%, 1)',
  accent8: 'hsla(0, 0%, 21.0%, 1)',
  accent9: 'hsla(0, 0%, 9.1%, 1)',
  accent10: 'hsla(0, 0%, 4.0%, 1)',
  accent11: 'hsla(0, 0%, 98.0%, 1)',
  accent12: 'hsla(0, 0%, 100%, 1)',
}

// accent — dark mode. inverse of the dark surface, so 9 lands near-white and
// the on-fill text (11/12) is near-black.
const accentDark = {
  accent1: 'hsla(0, 0%, 11.8%, 1)',
  accent2: 'hsla(0, 0%, 17.0%, 1)',
  accent3: 'hsla(0, 0%, 24.0%, 1)',
  accent4: 'hsla(0, 0%, 34.0%, 1)',
  accent5: 'hsla(0, 0%, 45.2%, 1)',
  accent6: 'hsla(0, 0%, 56.0%, 1)',
  accent7: 'hsla(0, 0%, 68.0%, 1)',
  accent8: 'hsla(0, 0%, 79.0%, 1)',
  accent9: 'hsla(0, 0%, 89.8%, 1)',
  accent10: 'hsla(0, 0%, 100%, 1)',
  accent11: 'hsla(0, 0%, 5.5%, 1)',
  accent12: 'hsla(0, 0%, 2.4%, 1)',
}


export { lightPalette, darkPalette, accentLight, accentDark }

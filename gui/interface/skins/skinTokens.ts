// Lightweight skin color/font tokens separated from the WGSL shader and audio
// skin definitions so default 'system' skin builds do not eagerly load skins.

export const CHROME_ACID = '#8ae62e'
export const CHROME_GROUND = { light: '#d6e0dc', dark: '#050807' } as const
export const CHROME_FONT_UI = '"Jura", "Jura-Medium", system-ui, -apple-system, sans-serif'
export const CHROME_FONT_MONO = '"JetBrains Mono", Menlo, ui-monospace, monospace'

export const TE_SIGNAL = '#ec5b2b'
export const TE_LCD_INK = '#f1efe9'
export const TE_GROUND = { light: '#d8d8d6', dark: '#171717' } as const
export const TE_FONT_UI = '"Contrast", system-ui, -apple-system, sans-serif'
export const TE_FONT_LCD = '"DSEG14 Classic", "JetBrains Mono", monospace'
export const TE_FONT_MECH = '"Jura", "JetBrains Mono", monospace'

export const RETRO_GROUND = { light: '#f5f6f8', dark: '#202833' } as const
export const RETRO_SETTINGS_GROUND = { light: '#c5ccd4', dark: '#1e2631' } as const
export const RETRO_SETTINGS_TITLE = { light: '#4c566c', dark: '#b8c7d8' } as const
export const RETRO_SETTINGS_DIVIDER = { light: '#cfd5dc', dark: '#354251' } as const
export const RETRO_SETTINGS_ACCENT = { light: '#237ac4', dark: '#6cbcff' } as const
export const RETRO_BAR = '#27303c'
export const RETRO_BAR_TEXT = '#f7faff'
export const RETRO_LINK = { light: '#1766ad', dark: '#82bfff' } as const
export const RETRO_INPUT = '#f9fafc'
export const RETRO_TAB_IDLE = '#a3acb7'
export const RETRO_TAB_ACTIVE = '#6cbcff'
export const RETRO_INPUT_TEXT = '#222c38'

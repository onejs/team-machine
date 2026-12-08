import { systemColor } from 'one'
import { IS_MACOS } from '~/features/tm/platform'

// text, hairline, highlight and accent colours by role. the Mac reads AppKit's own
// so chrome follows the system appearance; web and Linux read the app theme.
export const ink = IS_MACOS
  ? {
      label: systemColor.label,
      secondary: systemColor.secondaryLabel,
      tertiary: systemColor.tertiaryLabel,
      separator: systemColor.separator,
      hover: '-apple-system-quaternary-fill',
      pressed: '-apple-system-tertiary-fill',
      accent: systemColor.systemBlue,
    }
  : {
      label: 'var(--color12)',
      secondary: 'var(--color10)',
      tertiary: 'var(--color9)',
      separator: 'var(--color4)',
      hover: 'var(--color3)',
      pressed: 'var(--color4)',
      accent: 'var(--accent10)',
    }

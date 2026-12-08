import { IS_LINUX, IS_MACOS, IS_WEB } from '~/features/tm/platform'

export const BROWSER_BACKGROUND = 'var(--workspaceBg, light-dark(#ffffff, #0b0c0e))'
export const SIDEBAR_BACKGROUND = 'var(--sidebarBg, light-dark(#f6f6f7, #111215))'
export const SIDEBAR_HEADER_BACKGROUND = 'light-dark(rgba(246, 246, 247, 0.84), rgba(17, 18, 21, 0.84))'
// clear native-matching selection pill contrast on light and dark sidebars
export const SIDEBAR_SELECTED_BACKGROUND = 'light-dark(rgba(0, 0, 0, 0.065), rgba(255, 255, 255, 0.1))'
export const HEADER_BACKGROUND = 'var(--headerBg, light-dark(rgba(255, 255, 255, 0.86), rgba(11, 12, 14, 0.86)))'
export const WORKSPACE_BACKGROUND = IS_MACOS
  ? 'transparent'
  : IS_WEB || IS_LINUX
    ? SIDEBAR_BACKGROUND
    : 'var(--background)'

import type { Href } from 'one'

// only the Mac keeps settings in a window of its own
export const openInMainWindow: ((href: Href) => void) | undefined = undefined

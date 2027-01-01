import { openWindow, type Href } from 'one'

type Navigate = (href: Href) => void
let navigate: Navigate | undefined
let pending: Href | undefined

// each window has its own router, so the main one lends its to the others
export function bindMainWindow(next: Navigate) {
  navigate = next
  if (pending !== undefined) next(pending)
  pending = undefined
  return () => {
    if (navigate === next) navigate = undefined
  }
}

export function openInMainWindow(href: Href) {
  if (navigate) navigate(href)
  else pending = href
  void openWindow('main')
}

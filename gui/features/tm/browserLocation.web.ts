export function getBrowserLocation(): Pick<URL, 'href' | 'hostname' | 'origin' | 'pathname' | 'protocol' | 'search'> | undefined {
  return typeof location !== 'undefined' ? location : undefined
}

export function replaceBrowserHistory(state: unknown, title: string, url: string): void {
  if (typeof history !== 'undefined') history.replaceState(state, title, url)
}

export function getBrowserSessionStorage(): Storage | undefined {
  return typeof sessionStorage !== 'undefined' ? sessionStorage : undefined
}

export function reloadBrowser(): boolean {
  if (typeof location === 'undefined') return false
  location.reload()
  return true
}

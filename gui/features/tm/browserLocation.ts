export function getBrowserLocation(): Pick<URL, 'href' | 'hostname' | 'origin' | 'pathname' | 'protocol' | 'search'> | undefined {
  return undefined
}

export function replaceBrowserHistory(_state: unknown, _title: string, _url: string): void {}

export function getBrowserSessionStorage(): Storage | undefined {
  return undefined
}

export function reloadBrowser(): boolean {
  return false
}

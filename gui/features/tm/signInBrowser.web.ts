import { isLoopbackDaemonUrl } from './localDaemonToken'

export function signInBrowser(local: string) {
  if (!isLoopbackDaemonUrl(local)) throw new Error('Open Team Machine on the computer running it, or use the iPhone app.')
  // reserve the tab in the user gesture, before waiting for the provider
  let tab = window.open('about:blank', '_blank')
  if (tab) tab.opener = null
  return {
    async open(url: string): Promise<string | undefined> {
      if (!tab || tab.closed) tab = window.open('about:blank', '_blank')
      if (tab) {
        tab.opener = null
        tab.location.replace(url)
      }
      return undefined
    },
    close() { tab?.close() },
  }
}

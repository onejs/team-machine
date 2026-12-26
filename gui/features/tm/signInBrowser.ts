import { openExternalUrl } from '~/interface/platform/siteActions'

export function signInBrowser(_local: string) {
  return {
    async open(url: string): Promise<string | undefined> {
      if (!await openExternalUrl(url)) throw new Error('Could not open your browser.')
      return undefined
    },
    close() {},
  }
}

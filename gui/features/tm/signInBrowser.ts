import { openSignInPage } from './signInPage'

export function signInBrowser(_local: string) {
  return {
    open: (url: string): Promise<string | undefined> => openSignInPage(url),
    close() {},
  }
}

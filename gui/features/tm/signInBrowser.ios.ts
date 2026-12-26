import { CloudProxy } from '../../native/CloudProxyHost/CloudProxy.swift'
import { openSignInPage, signInReturns } from './signInPage'

export function signInBrowser(_local: string) {
  return {
    open: (url: string): Promise<string | undefined> => signInReturns(url) ? CloudProxy.openSignIn(url) : openSignInPage(url),
    close: () => CloudProxy.cancelSignIn(),
  }
}

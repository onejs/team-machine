import { CloudProxy } from '../../native/CloudProxyHost/CloudProxy.swift'

export function signInBrowser(_local: string) {
  return {
    open: (url: string) => CloudProxy.openSignIn(url),
    close: () => CloudProxy.cancelSignIn(),
  }
}

import { openExternalUrl } from '~/interface/platform/siteActions'
import { SignInReturn } from '../../native/SignInReturn/SignInReturn.kt'

export function signInBrowser(_local: string) {
  let closed = false
  let listening = false
  return {
    async open(link: string): Promise<string | undefined> {
      const url = new URL(link)
      const state = url.searchParams.get('state')
      const redirect = url.searchParams.get('redirect_uri')
      if (url.protocol !== 'https:' || !state || !redirect) throw new Error('Invalid sign-in page.')
      const first = !listening
      if (first) {
        listening = true
        await SignInReturn.listen(redirect)
      }
      if (closed) return ''
      if (!await openExternalUrl(link)) throw new Error('Could not open your browser.')
      if (first) return SignInReturn.receive(state)
      return undefined
    },
    close() {
      closed = true
      void SignInReturn.close()
    },
  }
}

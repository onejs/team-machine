import { openExternalUrl } from '~/interface/platform/siteActions'

// a page with no return address approves a code instead, and the machine learns the result from the provider
export const signInReturns = (link: string) => new URL(link).searchParams.has('redirect_uri')

export async function openSignInPage(link: string): Promise<undefined> {
  if (!await openExternalUrl(link)) throw new Error('Could not open your browser.')
}

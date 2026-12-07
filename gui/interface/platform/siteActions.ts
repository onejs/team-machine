import { One } from 'one'
export { openExternalUrl, popOutSiteUrl } from './siteActionNavigation'

export async function copyText(text: string) {
  try {
    return await One.Clipboard.setString(text)
  } catch {
    return false
  }
}

import { Linking } from './linking'

export async function openExternalUrl(url: string) {
  try {
    await Linking.open(url)
    return true
  } catch {
    return false
  }
}

export async function popOutSiteUrl(url: string) {
  return openExternalUrl(url)
}

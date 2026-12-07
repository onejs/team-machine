export function displaySiteNavigationUrl(navigationUrl: string | undefined, siteUrl: string, proxyUrl?: string) {
  if (!navigationUrl) return siteUrl
  if (!proxyUrl) return navigationUrl

  const proxyRoot = proxyUrl.split(/[?#]/)[0]
  if (!navigationUrl.startsWith(proxyRoot)) return navigationUrl

  const suffix = navigationUrl.slice(proxyRoot.length)
  if (!suffix || suffix.startsWith('?') || suffix.startsWith('#')) return siteUrl

  try {
    const base = siteUrl.endsWith('/') ? siteUrl : `${siteUrl}/`
    const canonical = new URL(suffix, base)
    canonical.searchParams.delete('token')
    return canonical.toString()
  } catch {
    return siteUrl
  }
}

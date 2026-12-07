import type { Site } from '../types'

export async function registerCloudSiteProxy(
  _site: Site,
  _targetURL: string,
): Promise<{ readonly url: string; readonly dispose: () => void }> {
  throw new Error('This device has no route to that machine.')
}

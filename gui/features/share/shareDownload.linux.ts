import type { ShareItem } from '~/features/tm/types'
import { openExternalUrl } from '~/interface/platform/siteActions'

export async function downloadOrShareItem(
  item: ShareItem,
  options?: { viewUrl?: string; localUri?: string },
): Promise<boolean> {
  const url = item.url || options?.viewUrl || options?.localUri
  if (!url) return false
  return openExternalUrl(url)
}

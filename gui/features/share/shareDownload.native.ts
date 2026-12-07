import { shareContent } from '~/interface/platform/shareContent'
import type { ShareItem } from '~/features/tm/types'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { cacheCloudShareFile } from './cloudShareFile.native'
import { cacheShareFile, getCachedShareFile } from './shareCache.native'

/**
 * Downloads or exports a shared file or URL on native mobile.
 *
 * For files, ensures the local cached copy exists and invokes iOS UIActivityViewController
 * via the platform share service. This provides native "Save Image" / "Save Video" (to Photos), "Save to Files"
 * (to iCloud Drive / local storage), AirDrop, and inter-app sharing.
 * For URLs, shares the URL via the native share sheet.
 */
export async function downloadOrShareItem(
  item: ShareItem,
  options?: { viewUrl?: string; localUri?: string }
): Promise<boolean> {
  try {
    if (item.kind === 'url') {
      const url = item.url || options?.viewUrl
      if (!url) return false
      await shareContent({
        url,
        title: item.title || 'Shared link',
      })
      return true
    }

    let fileUri = options?.localUri
    if (!fileUri) {
      const cached = await getCachedShareFile(item)
      if (cached?.cached && cached.uri) {
        fileUri = cached.uri
      } else {
        const cloud = cloudConnectionMode() === 'edge'
        const result = cloud
          ? await cacheCloudShareFile(item)
          : options?.viewUrl
            ? await cacheShareFile(item, options.viewUrl)
            : undefined
        if (result?.uri) {
          fileUri = result.uri
        }
      }
    }

    if (!fileUri) {
      if (options?.viewUrl) {
        await shareContent({
          url: options.viewUrl,
          title: item.title || 'Shared file',
        })
        return true
      }
      return false
    }

    await shareContent({
      url: fileUri,
      title: item.title || 'Shared file',
    })
    return true
  } catch (_error) {
    // User cancelled share sheet or export aborted
    return false
  }
}

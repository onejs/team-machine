import type { ShareItem } from '~/features/tm/types'

/**
 * Downloads or shares a shared item.
 * Web/desktop fallback: triggers browser download via an anchor element.
 */
export async function downloadOrShareItem(
  item: ShareItem,
  options?: { viewUrl?: string; localUri?: string }
): Promise<boolean> {
  const url = options?.localUri || options?.viewUrl || item.url
  if (!url) return false

  if (typeof document !== 'undefined') {
    const a = document.createElement('a')
    a.href = url
    a.download = item.title || 'download'
    a.target = '_blank'
    document.body.appendChild(a)
    a.click()
    document.body.removeChild(a)
    return true
  }

  return false
}

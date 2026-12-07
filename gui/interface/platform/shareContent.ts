import { One } from 'one'

export type ShareContent = { title?: string } & (
  | { message: string; url?: string }
  | { message?: string; url: string }
)

export async function shareContent(content: ShareContent): Promise<void> {
  if (One.platform === 'ios') {
    const items: Parameters<typeof One.Share.share>[0] = []
    if (content.message !== undefined) items.push({ type: 'text', value: content.message })
    if (content.url !== undefined) {
      items.push({ type: content.url.startsWith('file:') ? 'file' : 'url', value: content.url })
    }
    await One.Share.share(items)
    return
  }
  await One.openShare(content)
}

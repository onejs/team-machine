import { One } from 'one'

export async function pickAttachmentPaths(): Promise<string[]> {
  if (One.platform !== 'macos' && One.platform !== 'linux') return []
  const result = await One.DocumentPicker.getDocument({ multiple: true })
  return result.assets?.map(({ uri }) => decodeURIComponent(new URL(uri).pathname)) ?? []
}

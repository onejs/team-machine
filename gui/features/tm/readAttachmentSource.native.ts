import { One } from 'one'

export async function openAttachmentSource(uri: string, _blob?: Blob) {
  const file = new One.FileSystem.File(uri)
  const handle = file.open(One.FileSystem.FileMode.ReadOnly)
  return { size: file.size, read: (length: number) => handle.readBytes(length), close: () => handle.close() }
}

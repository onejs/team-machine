import { One } from 'one'

export async function openAttachmentSource(uri: string, blob?: Blob) {
  if (blob instanceof Blob) {
    let offset = 0
    return {
      size: blob.size,
      async read(length: number) {
        const bytes = new Uint8Array(await blob.slice(offset, offset + length).arrayBuffer())
        offset += bytes.byteLength
        return bytes
      },
      close() {},
    }
  }
  const file = new One.FileSystem.File(uri)
  const handle = file.open(One.FileSystem.FileMode.ReadOnly)
  return {
    size: file.size,
    read: (length: number) => handle.readBytes(length),
    close: () => handle.close(),
  }
}

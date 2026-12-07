export async function openAttachmentSource(uri: string, blob?: Blob) {
  if (!(blob instanceof Blob)) {
    const response = await fetch(uri)
    if (!response.ok) throw new Error(`Could not read attachment (${response.status})`)
    blob = await response.blob()
  }
  const file = blob
  let offset = 0
  return {
    size: file.size,
    async read(length: number) {
      const bytes = new Uint8Array(await file.slice(offset, offset + length).arrayBuffer())
      offset += bytes.byteLength
      return bytes
    },
    close() {},
  }
}

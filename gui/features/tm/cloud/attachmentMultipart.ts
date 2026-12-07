// the owner daemon's multipart attachment route, encoded by hand so every
// header is exact. a FormData Blob rewrites `text/plain` to
// `text/plain;charset=utf-8`, which the owner's type check rejects, and a
// capability proof binds the request content type as visible ASCII with no
// spaces, so the boundary parameter follows the semicolon directly.
export function attachmentMultipart(options: {
  readonly sessionID: string
  readonly name: string
  readonly mimeType: string
  readonly bytes: Uint8Array
  readonly chunk?: string
  readonly randomBytes: (length: number) => Uint8Array
}) {
  const boundary = `team-machine-${Array.from(options.randomBytes(18), (byte) =>
    byte.toString(16).padStart(2, '0'),
  ).join('')}`
  const prefix = new TextEncoder().encode(
    `--${boundary}\r\nContent-Disposition: form-data; name="session_id"\r\n\r\n${options.sessionID.replace(/[\r\n]/g, '')}\r\n` +
      `--${boundary}\r\nContent-Disposition: form-data; name="${options.chunk ? 'chunk' : 'file'}"; filename="${options.name.replace(/["\r\n]/g, '_')}"\r\n` +
      `Content-Type: ${options.mimeType.replace(/[\r\n]/g, '')}\r\n\r\n`,
  )
  const suffix = new TextEncoder().encode(`\r\n--${boundary}--\r\n`)
  const body = new Uint8Array(prefix.byteLength + options.bytes.byteLength + suffix.byteLength)
  body.set(prefix)
  body.set(options.bytes, prefix.byteLength)
  body.set(suffix, prefix.byteLength + options.bytes.byteLength)
  return { body, contentType: `multipart/form-data;boundary=${boundary}` }
}

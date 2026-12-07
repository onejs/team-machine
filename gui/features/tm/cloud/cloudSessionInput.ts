export type CloudSessionInputClient = {
  request(
    method: 'POST',
    path: string,
    query: string,
    body: Uint8Array,
    contentType: string,
  ): Promise<{ readonly prelude: { readonly status: number } }>
}

export async function postCloudSessionInput(
  client: CloudSessionInputClient,
  options: { readonly sessionID: string; readonly bytesB64: string },
): Promise<void> {
  if (!/^[A-Za-z0-9._:-]{1,256}$/.test(options.sessionID)) {
    throw new Error('invalid cloud session input target')
  }
  if (!options.bytesB64) throw new Error('cloud session input must not be empty')
  const response = await client.request(
    'POST',
    `/api/sessions/${options.sessionID}/input`,
    '',
    new TextEncoder().encode(JSON.stringify({ bytes_b64: options.bytesB64 })),
    'application/json',
  )
  if (response.prelude.status < 200 || response.prelude.status >= 300) {
    throw new Error(`cloud session input failed: ${response.prelude.status}`)
  }
}

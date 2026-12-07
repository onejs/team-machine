import { expect, test } from 'bun:test'

import {
  postCloudSessionInput,
  type CloudSessionInputClient,
} from './cloudSessionInput'

test('cloud session input posts the daemon input contract through its capability', async () => {
  let request:
    | {
        method: string
        path: string
        query: string | undefined
        body: Uint8Array | undefined
        contentType: string | undefined
      }
    | undefined
  const client: CloudSessionInputClient = {
    async request(method, path, query, body, contentType) {
      request = { method, path, query, body, contentType }
      return {
        prelude: { version: 1, status: 200, headers: {} },
        body: new Uint8Array(),
      }
    },
  }

  await postCloudSessionInput(client, { sessionID: 'm10004', bytesB64: 'G1tB' })

  expect(request?.method).toBe('POST')
  expect(request?.path).toBe('/api/sessions/m10004/input')
  expect(request?.query).toBe('')
  expect(request?.contentType).toBe('application/json')
  expect(JSON.parse(new TextDecoder().decode(request?.body))).toEqual({ bytes_b64: 'G1tB' })
})

test('cloud session input rejects invalid targets, empty bytes, and failed delivery', async () => {
  const client: CloudSessionInputClient = {
    async request() {
      return {
        prelude: { version: 1, status: 403, headers: {} },
        body: new Uint8Array(),
      }
    },
  }

  await expect(
    postCloudSessionInput(client, { sessionID: '../other', bytesB64: 'YQ==' }),
  ).rejects.toThrow('invalid cloud session input target')
  await expect(
    postCloudSessionInput(client, { sessionID: 'm10004', bytesB64: '' }),
  ).rejects.toThrow('must not be empty')
  await expect(
    postCloudSessionInput(client, { sessionID: 'm10004', bytesB64: 'YQ==' }),
  ).rejects.toThrow('cloud session input failed: 403')
})

import { expect, test } from 'bun:test'

import { routeTerminalInput, terminalInputModeAvailable } from './terminalInputTransport'

test('terminal input routes daemon and edge without crossing transports', async () => {
  const calls: string[] = []
  await routeTerminalInput({
    mode: 'daemon',
    sessionID: 'm10001',
    bytesB64: 'Gw==',
    sendDaemon: () => calls.push('daemon'),
    sendEdge: async () => {
      calls.push('edge')
    },
  })
  expect(calls).toEqual(['daemon'])

  let edgeInput: { readonly sessionID: string; readonly bytesB64: string } | undefined
  await routeTerminalInput({
    mode: 'edge',
    sessionID: 'm10002',
    bytesB64: 'CQ==',
    sendDaemon: () => calls.push('daemon-again'),
    sendEdge: async (input) => {
      edgeInput = input
    },
  })
  expect(edgeInput).toEqual({ sessionID: 'm10002', bytesB64: 'CQ==' })
  expect(calls).toEqual(['daemon'])
})

test('terminal input is unavailable without an active daemon or edge carrier', async () => {
  expect(terminalInputModeAvailable('daemon')).toBe(true)
  expect(terminalInputModeAvailable('edge')).toBe(true)
  expect(terminalInputModeAvailable('blocked')).toBe(false)
  expect(terminalInputModeAvailable('browser')).toBe(false)

  for (const mode of ['blocked', 'browser'] as const) {
    await expect(
      routeTerminalInput({
        mode,
        sessionID: 'm10003',
        bytesB64: 'DQ==',
        sendDaemon: () => {
          throw new Error('unexpected daemon input')
        },
        sendEdge: async () => {
          throw new Error('unexpected edge input')
        },
      }),
    ).rejects.toThrow('active terminal connection')
  }
})

test('the daemon carrier is awaited so a rejecting detached POST surfaces', async () => {
  // the detached lane's sendDaemon is an async POST. if routeTerminalInput did not
  // await it, a failed send would resolve the caller's promise and its catch could
  // never fire — the silent-drop shape this lane exists to avoid.
  await expect(
    routeTerminalInput({
      mode: 'daemon',
      sessionID: 'm10004',
      bytesB64: 'Gw==',
      sendDaemon: async () => {
        throw new Error('input POST failed')
      },
      sendEdge: async () => {
        throw new Error('unexpected edge input')
      },
    }),
  ).rejects.toThrow('input POST failed')
})

import { expect, test } from 'bun:test'
import { createTeamMachine, TeamMachineError } from '../src/index.js'

test('client sends encoded requests and preserves daemon errors', async () => {
  const requests: Request[] = []
  const client = createTeamMachine({
    baseUrl: 'http://localhost:7777/',
    token: 'daemon-token',
    actor: { id: 'agent', token: 'actor-token' },
    fetch: async (input) => {
      const request = input as Request
      requests.push(request)
      if (requests.length === 3) return Response.json({ error: 'denied' }, { status: 403 })
      return Response.json(requests.length === 1 ? [] : { id: 'task' })
    },
  })

  expect(await client.sessions.list({ scope: 'a b', all: false })).toEqual([])
  expect(requests[0]?.url).toBe('http://localhost:7777/api/sessions?scope=a+b&all=false&lineage=false')
  expect(requests[0]?.headers.get('authorization')).toBe('Bearer daemon-token')
  expect(requests[0]?.headers.get('x-team-machine-actor-id')).toBe('agent')
  expect(requests[0]?.headers.get('x-team-machine-actor-token')).toBe('actor-token')
  await client.tasks.update('a/b', { title: 'new title' })
  expect(requests[1]?.url).toBe('http://localhost:7777/api/tasks/a%2Fb')
  expect(requests[1]?.method).toBe('POST')
  expect(requests[1]?.headers.get('content-type')).toBe('application/json')
  expect(await requests[1]?.json()).toEqual({ title: 'new title', receipt: false })
  await expect(client.tasks.list()).rejects.toMatchObject({
    name: 'TeamMachineError', status: 403, body: { error: 'denied' }, message: 'denied',
  } satisfies Partial<TeamMachineError>)
})

import { describe, expect, test } from 'bun:test'
import {
  acknowledgePendingFleetPolicy,
  applyPolicyDraft,
  beginPendingFleetPolicy,
  dropPendingFleetPolicy,
  readPendingFleetPolicies,
  reconcilePendingFleetPolicies,
  withPendingFleetPolicies,
  type PolicySummary,
} from './fleetPolicy'

const emptySummary: PolicySummary = { standing: [], temporary: [], recent: [] }

describe('fleetPolicy optimistic reducer', () => {
  test('adds, edits, and removes standing status notes newest-first', () => {
    const added = applyPolicyDraft(emptySummary, {
      id: 'p-1',
      topic: 'Status',
      kind: 'standing',
      text: 'focusing on demos',
    }, 100)
    expect(added.standing.map((entry) => [entry.id, entry.text])).toEqual([['p-1', 'focusing on demos']])
    expect(added.recent).toHaveLength(1)

    const edited = applyPolicyDraft(added, {
      id: 'p-2',
      topic: 'Status',
      kind: 'standing',
      text: 'quiet hourly shares only',
      replaces: 'p-1',
    }, 200)
    expect(edited.standing.map((entry) => [entry.id, entry.text])).toEqual([['p-2', 'quiet hourly shares only']])
    expect(edited.recent.map((entry) => entry.id)).toEqual(['p-2', 'p-1'])

    const removed = applyPolicyDraft(edited, {
      id: 'p-3',
      topic: 'Status',
      kind: 'standing',
      text: '',
      replaces: 'p-2',
      removed: true,
    }, 300)
    expect(removed.standing).toEqual([])
    expect(removed.recent.map((entry) => entry.id)).toEqual(['p-3', 'p-2', 'p-1'])
  })

  test('folds and reconciles pending edge drafts without duplicating settled rows', () => {
    beginPendingFleetPolicy('m-1', {
      id: 'edge-1',
      topic: 'Quota',
      kind: 'standing',
      text: 'resets available',
    }, 500)
    const optimistic = withPendingFleetPolicies('m-1', emptySummary, readPendingFleetPolicies())
    expect(optimistic?.standing.map((entry) => entry.id)).toEqual(['edge-1'])

    const settled: PolicySummary = {
      standing: [{ id: 'edge-1', topic: 'Quota', kind: 'standing', text: 'resets available', created_at_ms: 505, author: 'nate' }],
      temporary: [],
      recent: [{ id: 'edge-1', topic: 'Quota', kind: 'standing', text: 'resets available', created_at_ms: 505, author: 'nate' }],
    }
    reconcilePendingFleetPolicies('m-1', settled)
    expect(readPendingFleetPolicies()).toEqual([])
    dropPendingFleetPolicy('edge-1')
  })

  test('an acknowledged draft cannot replace newer standing policy after history rolls over', () => {
    const draft = { id: 'delayed', kind: 'standing', topic: 'Status', text: 'older note' } as const
    beginPendingFleetPolicy('m-1', draft, 500)
    acknowledgePendingFleetPolicy(draft.id, 100)
    let projected = emptySummary
    for (let index = 0; index < 50; index++) {
      projected = applyPolicyDraft(projected, { ...draft, id: `newer-${index}`, text: 'newer note' }, 200 + index)
    }
    expect(withPendingFleetPolicies('m-1', projected, readPendingFleetPolicies())).toEqual(projected)
    reconcilePendingFleetPolicies('m-1', projected)
    expect(readPendingFleetPolicies()).toEqual([])
  })
})

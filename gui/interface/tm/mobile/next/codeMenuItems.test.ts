import { describe, expect, test } from 'bun:test'
import { buildCodeMenuItems, type CodeMenuItem } from './codeMenuItems'

const repos = [
  { id: 'repo-a', name: 'alpha' },
  { id: 'repo-b', name: 'beta' },
]
const sources = [
  { id: 'wt-1', title: 'This machine' },
  { id: 'wt-2', title: 'builder-64' },
]

function pickerOf(items: CodeMenuItem[], id: string) {
  return items.find((item) => item.type === 'picker' && item.id === id)
}

// One's Swift.Menu throws on a picker with no children, on a picker child that
// is not an action, and on a selection matching no child id
// (flattenMenuItems): a throw there redboxes the route. every case below holds
// the builder to that contract without importing One's internals.
function expectValidMenu(items: CodeMenuItem[]) {
  const ids = new Set<string>()
  for (const item of items) {
    expect(item.id.length).toBeGreaterThan(0)
    expect(ids.has(item.id)).toBe(false)
    ids.add(item.id)
    if (item.type !== 'picker') continue
    expect(item.children.length).toBeGreaterThan(0)
    for (const child of item.children) {
      expect(child.type).toBe('action')
      expect(ids.has(child.id)).toBe(false)
      ids.add(child.id)
    }
    expect(item.children.some((child) => child.id === item.selection)).toBe(true)
  }
}

describe('buildCodeMenuItems', () => {
  test('no repositories omits the pickers and keeps a disabled refresh', () => {
    const items = buildCodeMenuItems({
      repositories: [],
      repositoryId: undefined,
      sources: [],
      sourceId: undefined,
      loading: false,
    })
    expect(pickerOf(items, 'repository')).toBeUndefined()
    expect(pickerOf(items, 'source')).toBeUndefined()
    const refresh = items.find((item) => item.id === 'refresh')
    expect(refresh?.type).toBe('action')
    expect(refresh && refresh.type === 'action' && refresh.disabled).toBe(true)
    expectValidMenu(items)
  })

  test('a stored repository that is gone falls back to the first row', () => {
    const items = buildCodeMenuItems({
      repositories: repos,
      repositoryId: 'gone',
      sources,
      sourceId: 'wt-2',
      loading: false,
    })
    const repository = pickerOf(items, 'repository')
    expect(repository?.type === 'picker' && repository.selection).toBe('repo-a')
    const source = pickerOf(items, 'source')
    expect(source?.type === 'picker' && source.selection).toBe('wt-2')
    expectValidMenu(items)
  })

  test('stored picks that still exist stay selected', () => {
    const items = buildCodeMenuItems({
      repositories: repos,
      repositoryId: 'repo-b',
      sources,
      sourceId: 'wt-1',
      loading: true,
    })
    const repository = pickerOf(items, 'repository')
    expect(repository?.type === 'picker' && repository.selection).toBe('repo-b')
    const source = pickerOf(items, 'source')
    expect(source?.type === 'picker' && source.selection).toBe('wt-1')
    const refresh = items.find((item) => item.id === 'refresh')
    expect(refresh && refresh.type === 'action' && refresh.title).toBe('Checking remote…')
    expectValidMenu(items)
  })
})

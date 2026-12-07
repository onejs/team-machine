import { expect, test } from 'bun:test'
import { createSelectionStore } from './selectionStore'
import {
  createSidebarScrubController,
  sessionIdForScrubRow,
  type ScrubElement,
  type ScrubPointerEvent,
} from './useWebSidebarScrub'

type MockNode = ScrubElement & {
  attrs: Record<string, string>
  tag?: string
  parent?: MockNode | null
  rect: { top: number; bottom: number; height: number }
  captured: Set<number>
}

function makeNode(
  attrs: Record<string, string> = {},
  opts: { tag?: string; parent?: MockNode | null; rect?: { top: number; bottom: number; height: number } } = {},
): MockNode {
  const captured = new Set<number>()
  const node: MockNode = {
    attrs,
    tag: opts.tag,
    parent: opts.parent ?? null,
    rect: opts.rect ?? { top: 40, bottom: 440, height: 400 },
    scrollTop: 0,
    captured,
    getAttribute(name) {
      return name in this.attrs ? this.attrs[name]! : null
    },
    getBoundingClientRect() {
      return this.rect
    },
    setPointerCapture(pointerId) {
      captured.add(pointerId)
    },
    hasPointerCapture(pointerId) {
      return captured.has(pointerId)
    },
    releasePointerCapture(pointerId) {
      captured.delete(pointerId)
    },
    closest(selector) {
      const parts = selector.split(',').map((s) => s.trim())
      let cur: MockNode | null = this
      while (cur) {
        if (parts.some((p) => matchesSelector(cur!, p))) return cur
        cur = cur.parent ?? null
      }
      return null
    },
  }
  return node
}

function matchesSelector(node: MockNode, selector: string): boolean {
  if (selector === '[data-session-id]') return 'data-session-id' in node.attrs
  if (selector === '[data-testid^="overview-row:"]') return !!node.attrs['data-testid']?.startsWith('overview-row:')
  if (selector === '[data-one-id="chats-list"]') return node.attrs['data-one-id'] === 'chats-list'
  if (selector === '[data-testid="overview-admin-list"]') return node.attrs['data-testid'] === 'overview-admin-list'
  if (selector === '[role="button"]') return node.attrs.role === 'button'
  if (selector === '[contenteditable="true"]') return node.attrs.contenteditable === 'true'
  return node.tag === selector
}

function pointerEvent(overrides: Partial<ScrubPointerEvent>): ScrubPointerEvent {
  return {
    target: null,
    currentTarget: null,
    pointerId: 1,
    pointerType: 'mouse',
    isPrimary: true,
    button: 0,
    buttons: 1,
    clientY: 60,
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
    preventDefault() {},
    stopPropagation() {},
    ...overrides,
  }
}

test('macOS press-and-hold drag scrubs across overview-row testids using scroll adapter', () => {
  const selection = createSelectionStore('s-0')
  let selectedId = 's-0'
  const commits: string[] = []
  const preloaded: string[] = []
  let scrollTop = 80
  const rows = ['s-0', 's-1', 's-2', 's-3', 's-4', 's-5']
  const rowHeight = 40

  const container = makeNode({ 'data-testid': 'overview-admin-list' }, { rect: { top: 40, bottom: 280, height: 240 } })
  const rowEl = makeNode({ 'data-testid': 'overview-row:s-2' }, { parent: container })
  const labelEl = makeNode({}, { parent: rowEl })

  const controller = createSidebarScrubController({
    allowTouch: true,
    selection,
    getSelectedId: () => selectedId,
    sessionAtOffset: (offset) => rows[Math.floor(offset / rowHeight)],
    selectSession: (id) => {
      selectedId = id
      commits.push(id)
    },
    preloadSession: (id) => {
      preloaded.push(id)
      return () => {}
    },
    getScroll: () => ({
      getScrollTop: () => scrollTop,
      setScrollTop: (y) => {
        scrollTop = y
      },
    }),
  })

  // One v3 macOS emits pointerType: 'touch' by default when core.pointerType is omitted
  controller.handlers.onPointerDownCapture(
    pointerEvent({ target: labelEl, currentTarget: container, pointerType: 'touch', clientY: 60 }),
  )
  expect(controller.isActive()).toBe(true)
  expect(container.hasPointerCapture(1)).toBe(true)
  expect(commits).toEqual(['s-2'])
  expect(selection.getActiveId()).toBe('s-2')

  // dragging down switches rows immediately without waiting for rAF, using scrollTop (80) + (clientY - 40)
  controller.handlers.onPointerMove(
    pointerEvent({ target: container, currentTarget: container, pointerType: 'touch', clientY: 100 }),
  )
  // offset = 80 + (100 - 40) = 140 -> index 3 ('s-3')
  expect(commits).toEqual(['s-2', 's-3'])

  controller.handlers.onPointerMove(
    pointerEvent({ target: container, currentTarget: container, pointerType: 'touch', clientY: 140 }),
  )
  // offset = 80 + (140 - 40) = 180 -> index 4 ('s-4')
  expect(commits).toEqual(['s-2', 's-3', 's-4'])

  controller.handlers.onPointerUp(
    pointerEvent({ target: container, currentTarget: container, pointerType: 'touch', clientY: 140, buttons: 0 }),
  )
  expect(controller.isActive()).toBe(false)
  expect(container.hasPointerCapture(1)).toBe(false)
  expect(selectedId).toBe('s-4')
  expect(preloaded).toEqual(['s-2', 's-3', 's-4'])
})

test('web touch events do not hijack scrolling, and nested buttons or right-click never start scrub', () => {
  const selection = createSelectionStore('s-0')
  const commits: string[] = []
  const container = makeNode({ 'data-one-id': 'chats-list' })
  const rowEl = makeNode({ 'data-session-id': 's-1' }, { parent: container })
  const disclosureBtn = makeNode({ role: 'button' }, { parent: rowEl })

  const webController = createSidebarScrubController({
    allowTouch: false,
    selection,
    getSelectedId: () => 's-0',
    sessionAtOffset: () => 's-1',
    selectSession: (id) => commits.push(id),
    preloadSession: () => () => {},
  })

  // web touch is ignored
  webController.handlers.onPointerDownCapture(
    pointerEvent({ target: rowEl, currentTarget: container, pointerType: 'touch' }),
  )
  expect(webController.isActive()).toBe(false)

  // clicking a nested disclosure button inside the row is ignored
  webController.handlers.onPointerDownCapture(
    pointerEvent({ target: disclosureBtn, currentTarget: container, pointerType: 'mouse' }),
  )
  expect(webController.isActive()).toBe(false)

  // right-click (button: 2) is ignored so native ContextMenu opens cleanly
  webController.handlers.onPointerDownCapture(
    pointerEvent({ target: rowEl, currentTarget: container, pointerType: 'mouse', button: 2, buttons: 2 }),
  )
  expect(webController.isActive()).toBe(false)
  expect(commits).toEqual([])
  expect(sessionIdForScrubRow(rowEl)).toBe('s-1')
})

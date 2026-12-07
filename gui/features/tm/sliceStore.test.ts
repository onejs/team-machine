import { describe, expect, test } from 'bun:test'
import { act, createElement, memo, useCallback } from 'react'
// @ts-expect-error react-reconciler ships runtime JS without bundled TypeScript declarations
import Reconciler from 'react-reconciler'
// @ts-expect-error react-reconciler/constants ships runtime JS without bundled TypeScript declarations
import { ConcurrentRoot, DefaultEventPriority } from 'react-reconciler/constants'

type TestSlices = {
  detail: Record<string, string>
  other: number
}

function createHeadlessRoot() {
  let currentUpdatePriority = DefaultEventPriority
  const reconciler = Reconciler({
    supportsMutation: true,
    supportsPersistence: false,
    supportsHydration: false,
    isPrimaryRenderer: false,
    noTimeout: -1,
    createInstance: () => ({}),
    createTextInstance: () => ({}),
    appendInitialChild: () => {},
    appendChild: () => {},
    appendChildToContainer: () => {},
    insertBefore: () => {},
    insertInContainerBefore: () => {},
    removeChild: () => {},
    removeChildFromContainer: () => {},
    commitTextUpdate: () => {},
    commitUpdate: () => {},
    finalizeInitialChildren: () => false,
    prepareUpdate: () => null,
    shouldSetTextContent: () => false,
    getRootHostContext: () => ({}),
    getChildHostContext: (parent: unknown) => parent,
    getPublicInstance: (instance: unknown) => instance,
    prepareForCommit: () => null,
    resetAfterCommit: () => {},
    preparePortalMount: () => {},
    scheduleTimeout: setTimeout,
    cancelTimeout: clearTimeout,
    clearContainer: () => {},
    getCurrentUpdatePriority: () => currentUpdatePriority,
    setCurrentUpdatePriority: (p: number) => {
      currentUpdatePriority = p
    },
    resolveUpdatePriority: () => currentUpdatePriority,
    maySuspendCommit: () => false,
    preloadInstance: () => true,
    startSuspendingCommit: () => {},
    suspendInstance: () => {},
    waitForCommitToBeReady: () => null,
    resetFormInstance: () => {},
    requestPostPaintCallback: () => {},
    shouldAttemptEagerTransition: () => false,
    trackSchedulerEvent: () => {},
    resolveEventType: () => null,
    resolveEventTimeStamp: () => -1.1,
    NotPendingTransition: null,
    HostTransitionContext: { $$typeof: Symbol.for('react.context'), _currentValue: null, _currentValue2: null, _threadCount: 0, Provider: null, Consumer: null } as never,
    detachDeletedInstance: () => {},
  } as never)
  const container = reconciler.createContainer(
    {},
    ConcurrentRoot,
    null,
    false,
    null,
    '',
    () => {},
    () => {},
    () => {},
    () => {},
  )
  return {
    render(node: ReturnType<typeof createElement>) {
      reconciler.updateContainer(node, container, null, null)
    },
    unmount() {
      reconciler.updateContainer(null, container, null, null)
    },
  }
}

describe('sliceStore concurrent selector isolation', () => {
  test('useSliceSelector skips re-renders on unrelated slice writes and updates on matching writes or key changes', async () => {
    const prevAct = Reflect.get(globalThis, 'IS_REACT_ACT_ENVIRONMENT')
    Object.assign(globalThis, {
      IS_REACT_ACT_ENVIRONMENT: true,
      __oneConcurrentStoreUpdates: true,
    })

    const mod = await import('./sliceStore')
    const Ctx = mod.createSliceStoreContext<TestSlices>()

    let renders = 0
    let selectCalls = 0
    let seen: string | undefined
    const Reader = memo(function Reader({ id }: { id: string }) {
      renders += 1
      const select = useCallback((d: TestSlices['detail']) => {
        selectCalls += 1
        return d[id]
      }, [id])
      seen = mod.useSliceSelector(Ctx, 'detail', select, 'missing')
      return createElement('span', null, seen ?? '')
    })

    function Harness({ slices, id }: { slices: TestSlices; id: string }) {
      const store = mod.usePublishedSliceStore(slices)
      return createElement(Ctx.Provider, { value: store }, createElement(Reader, { id }))
    }

    const root = createHeadlessRoot()
    try {
      act(() => {
        root.render(createElement(Harness, { slices: { detail: { a: 'one', b: 'x' }, other: 1 }, id: 'a' }))
      })
      expect(renders).toBe(1)
      expect(selectCalls).toBe(1)
      expect(seen).toBe('one')

      // updating another key in the same slice must not re-render Reader
      act(() => {
        root.render(createElement(Harness, { slices: { detail: { a: 'one', b: 'y' }, other: 1 }, id: 'a' }))
      })
      expect(renders).toBe(1)
      expect(selectCalls).toBe(2)
      expect(seen).toBe('one')

      // updating Reader's selected key re-renders with the new value
      const detail3 = { a: 'two', b: 'y' }
      act(() => {
        root.render(createElement(Harness, { slices: { detail: detail3, other: 1 }, id: 'a' }))
      })
      expect(renders).toBe(2)
      expect(selectCalls).toBe(3)
      expect(seen).toBe('two')

      // switching selector target on the same slice reads the new key once without an extra commit loop
      act(() => {
        root.render(createElement(Harness, { slices: { detail: detail3, other: 1 }, id: 'b' }))
      })
      expect(renders).toBe(3)
      expect(selectCalls).toBe(4)
      expect(seen).toBe('y')
    } finally {
      act(() => {
        root.unmount()
      })
      Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: prevAct })
      Reflect.deleteProperty(globalThis, '__oneConcurrentStoreUpdates')
    }
  })

  test('useSliceSelector custom isEqual skips re-renders without mutating selector state during render', async () => {
    const prevAct = Reflect.get(globalThis, 'IS_REACT_ACT_ENVIRONMENT')
    Object.assign(globalThis, {
      IS_REACT_ACT_ENVIRONMENT: true,
      __oneConcurrentStoreUpdates: true,
    })

    const mod = await import('./sliceStore')
    const Ctx = mod.createSliceStoreContext<TestSlices>()

    let renders = 0
    let seen: Record<string, string> | undefined
    const selectDetail = (d: TestSlices['detail']) => d
    const Reader = memo(function Reader({ watchKey }: { watchKey: string }) {
      renders += 1
      const isEqual = useCallback(
        (prev: Record<string, string>, next: Record<string, string>) => prev[watchKey] === next[watchKey],
        [watchKey],
      )
      seen = mod.useSliceSelector(Ctx, 'detail', selectDetail, 'missing', isEqual)
      return createElement('span', null, seen[watchKey] ?? '')
    })

    function Harness({ slices, watchKey }: { slices: TestSlices; watchKey: string }) {
      const store = mod.usePublishedSliceStore(slices)
      return createElement(Ctx.Provider, { value: store }, createElement(Reader, { watchKey }))
    }

    const root = createHeadlessRoot()
    try {
      const d1 = { a: '1', b: 'x' }
      act(() => {
        root.render(createElement(Harness, { slices: { detail: d1, other: 0 }, watchKey: 'a' }))
      })
      expect(renders).toBe(1)
      expect(seen).toBe(d1)

      // new object reference with equal watched key must not re-render Reader
      const d2 = { a: '1', b: 'y' }
      act(() => {
        root.render(createElement(Harness, { slices: { detail: d2, other: 0 }, watchKey: 'a' }))
      })
      expect(renders).toBe(1)
      expect(seen).toBe(d1)

      // changing watched key re-renders with latest slice
      const d3 = { a: '2', b: 'y' }
      act(() => {
        root.render(createElement(Harness, { slices: { detail: d3, other: 0 }, watchKey: 'a' }))
      })
      expect(renders).toBe(2)
      expect(seen).toBe(d3)

      // changing comparator key refreshes cleanly to current slice
      act(() => {
        root.render(createElement(Harness, { slices: { detail: d3, other: 0 }, watchKey: 'b' }))
      })
      expect(renders).toBe(3)
      expect(seen).toBe(d3)

      // A -> B -> publish unseen A change -> A round-trip with stable comparators must see fresh A on first commit
      const eqA = (prev: Record<string, string>, next: Record<string, string>) => prev.a === next.a
      const eqB = (prev: Record<string, string>, next: Record<string, string>) => prev.b === next.b
      let roundTripSeenLog: Record<string, string>[] = []
      let roundTripLayoutLog: Record<string, string>[] = []
      const { useLayoutEffect } = await import('react')
      const RoundTrip = memo(function RoundTrip({
        eq,
      }: {
        eq: (prev: Record<string, string>, next: Record<string, string>) => boolean
      }) {
        const value = mod.useSliceSelector(Ctx, 'detail', selectDetail, 'missing', eq)
        roundTripSeenLog.push(value)
        useLayoutEffect(() => {
          roundTripLayoutLog.push(value)
        })
        return createElement('span', null, value.a ?? '')
      })
      function RoundTripHarness({
        slices,
        eq,
      }: {
        slices: TestSlices
        eq: (prev: Record<string, string>, next: Record<string, string>) => boolean
      }) {
        const store = mod.usePublishedSliceStore(slices)
        return createElement(Ctx.Provider, { value: store }, createElement(RoundTrip, { eq }))
      }
      const r1 = { a: '1', b: 'x' }
      const r2 = { a: '2', b: 'x' }
      act(() => {
        root.render(createElement(RoundTripHarness, { slices: { detail: r1, other: 0 }, eq: eqA }))
      })
      expect(roundTripSeenLog).toEqual([r1])
      expect(roundTripLayoutLog).toEqual([r1])
      act(() => {
        root.render(createElement(RoundTripHarness, { slices: { detail: r1, other: 0 }, eq: eqB }))
      })
      act(() => {
        root.render(createElement(RoundTripHarness, { slices: { detail: r2, other: 0 }, eq: eqB }))
      })
      // B skipped r2 because b stayed 'x'; switching back to stable eqA must observe r2 on its first render and layout commit
      roundTripSeenLog = []
      roundTripLayoutLog = []
      act(() => {
        root.render(createElement(RoundTripHarness, { slices: { detail: r2, other: 0 }, eq: eqA }))
      })
      expect(roundTripSeenLog).toEqual([r2])
      expect(roundTripLayoutLog).toEqual([r2])
    } finally {
      act(() => {
        root.unmount()
      })
      Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: prevAct })
      Reflect.deleteProperty(globalThis, '__oneConcurrentStoreUpdates')
    }
  })
})

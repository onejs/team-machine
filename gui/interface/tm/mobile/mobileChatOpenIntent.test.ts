import { strict as assert } from 'node:assert'
import { test } from 'bun:test'
import {
  consumeMobileChatOpenRequest,
  getMobileChatOpenRequest,
  mobileChatOpenRequestAction,
  openMobileChatOnIos,
  openMobileChatWithRuntime,
  rejectMobileChatOpenRequest,
  subscribeMobileChatOpenRequest,
} from './mobileChatOpenIntent'

test('mobile chat open intents queue, publish, and consume by token', async () => {
  const order: string[] = []
  const publishedTokens: Array<number | undefined> = []
  const unsubscribe = subscribeMobileChatOpenRequest(() => {
    publishedTokens.push(getMobileChatOpenRequest()?.token)
  })
  const opened = openMobileChatWithRuntime(
    {
      selectSession(sessionId) {
        order.push(`select:${sessionId}`)
        assert.equal(getMobileChatOpenRequest()?.sessionId, sessionId)
      },
      navigateToOverview() {
        order.push('navigate')
        assert.equal(getMobileChatOpenRequest()?.sessionId, 'm-open')
      },
    },
    '  m-open  '
  )

  assert.deepEqual(order, ['select:m-open', 'navigate'])
  const first = getMobileChatOpenRequest()
  assert.deepEqual(first, {
    sessionId: 'm-open',
    focusComposer: false,
    waitForSession: false,
    token: first?.token,
  })
  let firstResult: boolean | undefined
  void opened.then((result) => {
    firstResult = result
  })
  await Promise.resolve()
  assert.equal(firstResult, undefined)
  assert.equal(consumeMobileChatOpenRequest(first?.token ?? -1), true)
  assert.equal(await opened, true)

  const secondOpen = openMobileChatWithRuntime(
    { selectSession() {}, navigateToOverview() {} },
    'm-split',
    { focusComposer: true }
  )
  const second = getMobileChatOpenRequest()
  assert.equal(second?.sessionId, 'm-split')
  assert.equal(second?.focusComposer, true)
  assert.notEqual(second?.token, first?.token)

  // Re-opening the already-selected session still publishes a distinct request;
  // selection and root navigation may both be no-ops in this common case.
  const sameSessionOpen = openMobileChatWithRuntime(
    { selectSession() {}, navigateToOverview() {} },
    'm-split'
  )
  const sameSession = getMobileChatOpenRequest()
  assert.equal(sameSession?.sessionId, 'm-split')
  assert.notEqual(sameSession?.token, second?.token)
  assert.equal(await secondOpen, false)

  assert.equal(consumeMobileChatOpenRequest(first?.token ?? -1), false)
  assert.equal(consumeMobileChatOpenRequest(second?.token ?? -1), false)
  assert.equal(getMobileChatOpenRequest()?.token, sameSession?.token)
  assert.equal(consumeMobileChatOpenRequest(sameSession?.token ?? -1), true)
  assert.equal(await sameSessionOpen, true)
  assert.equal(getMobileChatOpenRequest(), undefined)
  assert.equal(consumeMobileChatOpenRequest(sameSession?.token ?? -1), false)

  const rejectedOpen = openMobileChatWithRuntime(
    { selectSession() {}, navigateToOverview() {} },
    'm-missing'
  )
  const rejected = getMobileChatOpenRequest()
  assert.equal(rejectMobileChatOpenRequest(rejected?.token ?? -1), true)
  assert.equal(await rejectedOpen, false)
  assert.equal(getMobileChatOpenRequest(), undefined)

  let selectedOnFailure = ''
  let navigateAfterSelectionFailure = 0
  assert.equal(
    await openMobileChatWithRuntime(
      {
        selectSession(sessionId) {
          selectedOnFailure = sessionId
        },
        navigateToOverview() {
          throw new Error('navigator not mounted')
        },
      },
      'm-retry',
      { focusComposer: true }
    ),
    false
  )
  assert.equal(selectedOnFailure, 'm-retry')
  const retry = getMobileChatOpenRequest()
  assert.equal(retry?.sessionId, 'm-retry')
  assert.equal(retry?.focusComposer, true)
  assert.equal(consumeMobileChatOpenRequest(retry?.token ?? -1), true)

  assert.equal(
    await openMobileChatWithRuntime(
      {
        selectSession() {
          throw new Error('selection store unavailable')
        },
        navigateToOverview() {
          navigateAfterSelectionFailure += 1
        },
      },
      'm-selection-retry'
    ),
    false
  )
  assert.equal(navigateAfterSelectionFailure, 0)
  const selectionRetry = getMobileChatOpenRequest()
  assert.equal(selectionRetry?.sessionId, 'm-selection-retry')
  assert.equal(consumeMobileChatOpenRequest(selectionRetry?.token ?? -1), true)

  let invalidRuntimeCalls = 0
  assert.equal(
    await openMobileChatWithRuntime(
      {
        selectSession() {
          invalidRuntimeCalls += 1
        },
        navigateToOverview() {
          invalidRuntimeCalls += 1
        },
      },
      '   '
    ),
    false
  )
  assert.equal(invalidRuntimeCalls, 0)
  assert.equal(getMobileChatOpenRequest(), undefined)
  assert.deepEqual(publishedTokens, [
    first?.token,
    undefined,
    second?.token,
    sameSession?.token,
    undefined,
    rejected?.token,
    undefined,
    retry?.token,
    undefined,
    selectionRetry?.token,
    undefined,
  ])
  unsubscribe()
})

test('a completed missing-session read rejects an intent exactly once', async () => {
  const opened = openMobileChatWithRuntime(
    { selectSession() {}, navigateToOverview() {} },
    'm-gone'
  )
  const request = getMobileChatOpenRequest()

  assert.equal(
    mobileChatOpenRequestAction({
      isFocused: true,
      requestSessionId: request?.sessionId ?? '',
      requestedSessionExists: false,
      requestedReadComplete: true,
      waitForSession: false,
      // Selection is deliberately absent: rejection must not depend on the
      // navigation handoff preserving it.
      selectedSessionId: undefined,
      effectiveTargetId: undefined,
    }),
    'reject'
  )
  assert.equal(rejectMobileChatOpenRequest(request?.token ?? -1), true)
  assert.equal(rejectMobileChatOpenRequest(request?.token ?? -1), false)
  assert.equal(await opened, false)
})

test('a server-confirmed new session waits for projection materialization', async () => {
  const opened = openMobileChatWithRuntime(
    { selectSession() {}, navigateToOverview() {} },
    'm-new',
    { focusComposer: true, waitForSession: true }
  )
  const request = getMobileChatOpenRequest()

  assert.equal(request?.waitForSession, true)
  assert.equal(
    mobileChatOpenRequestAction({
      isFocused: true,
      requestSessionId: request?.sessionId ?? '',
      requestedSessionExists: false,
      requestedReadComplete: true,
      waitForSession: request?.waitForSession ?? false,
      selectedSessionId: 'm-new',
      effectiveTargetId: undefined,
    }),
    'wait'
  )
  assert.equal(getMobileChatOpenRequest()?.token, request?.token)
  assert.equal(consumeMobileChatOpenRequest(request?.token ?? -1), true)
  assert.equal(await opened, true)
})

test('iOS opens uncached chats and verifies session availability for notifications', async () => {
  const events: string[] = []
  const known = new Set(['s-known'])
  let routerReady = true
  let committedSessionId: string | undefined

  const runtime = {
    isWide: () => false,
    isRouterReady: () => routerReady,
    isKnownSession: (id: string) => known.has(id),
    async pushSession(id: string) {
      events.push(`push:${id}`)
      committedSessionId = id
    },
    isSessionRouteCommitted: (id: string) => committedSessionId === id,
    selectSession(id: string) {
      events.push(`select:${id}`)
    },
    navigateToOverview() {
      events.push('overview')
    },
  }

  // Unavailable session falls through to Overview verification so alert delivery
  // does not ack/dedupe before the session exists.
  const unavailable = openMobileChatOnIos(runtime, 's-missing', { requireSession: true })
  assert.deepEqual(events, ['select:s-missing', 'overview'])
  const pendingMissing = getMobileChatOpenRequest()
  assert.equal(pendingMissing?.sessionId, 's-missing')
  assert.equal(rejectMobileChatOpenRequest(pendingMissing?.token ?? -1), true)
  assert.equal(await unavailable, false)

  // Queue another pending unavailable open, then push a known session: the push
  // supersedes the stale Overview handoff and resolves true once committed.
  events.length = 0
  const stale = openMobileChatOnIos(runtime, 's-stale', { requireSession: true })
  assert.equal(getMobileChatOpenRequest()?.sessionId, 's-stale')
  assert.equal(await openMobileChatOnIos(runtime, 's-known'), true)
  assert.equal(await stale, false)
  assert.equal(getMobileChatOpenRequest(), undefined)
  assert.deepEqual(events, ['select:s-stale', 'overview', 'push:s-known'])

  events.length = 0
  assert.equal(await openMobileChatOnIos(runtime, 's-uncached'), true)
  assert.deepEqual(events, ['push:s-uncached'])

  // When the router is not ready (e.g. cold launch), even a known session uses
  // the Overview handoff instead of pushing prematurely.
  events.length = 0
  routerReady = false
  const cold = openMobileChatOnIos(runtime, 's-known')
  assert.deepEqual(events, ['select:s-known', 'overview'])
  const pendingCold = getMobileChatOpenRequest()
  assert.equal(consumeMobileChatOpenRequest(pendingCold?.token ?? -1), true)
  assert.equal(await cold, true)

  // Deferred rejected async push stays pending until settlement and resolves false.
  routerReady = true
  let rejectPush!: (err: Error) => void
  let settled: boolean | undefined
  const deferredRejected = openMobileChatOnIos(
    {
      ...runtime,
      pushSession() {
        return new Promise<void>((_, reject) => {
          rejectPush = reject
        })
      },
    },
    's-known'
  )
  void deferredRejected.then((result) => {
    settled = result
  })
  await Promise.resolve()
  assert.equal(settled, undefined)
  rejectPush(new Error('route load failed'))
  assert.equal(await deferredRejected, false)

  // Silently cancelled or superseded push (resolves without committing the target
  // session route) resolves false so alert delivery stays retryable.
  committedSessionId = 's-other'
  assert.equal(
    await openMobileChatOnIos(
      {
        ...runtime,
        async pushSession() {
          // push resolved without switching away from s-other
        },
      },
      's-known'
    ),
    false
  )

  // Synchronous throw during direct push resolves false.
  assert.equal(
    await openMobileChatOnIos(
      {
        ...runtime,
        pushSession() {
          throw new Error('push failed')
        },
      },
      's-known'
    ),
    false
  )
})

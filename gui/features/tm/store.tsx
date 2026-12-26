import { MachineInvitationListener } from './useMachineChanges'
import {
  type Dispatch,
  type ReactNode,
  type RefObject,
  createContext,
  useContext,
  type SetStateAction,
  memo,
  startTransition,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react'
import { markChatMilestone } from './perfProbe'
import { clearKnownSessions, setKnownSessions } from './knownSessions'
import {
  TeamMachineClient,
  hydrateTeamMachineConfig,
  isTeamMachineConfigHydrated,
  type ApiWsEvent,
} from './api'
import { sameConnection } from './connectionStartup'
import { onMutationError, requestZeroClientReMint, useZeroConnectionState, useZeroCacheScope, useZeroSchemaGate } from './zeroClient'
import { connectionForZeroSchemaGate } from './zeroSchemaGateStatus'
import { useTeamMachineOverviewRowSources } from './useOverviewRows'
import { type LiveSubscriptionGate } from './liveSubscriptionGate'
import { SliceStore, createSliceStoreContext, usePublishedSliceStore, useSlice, useSliceSelector, useSliceWhen } from './sliceStore'
import { concurrentStoreUpdates } from './concurrentStoreUpdates'
import { sessionsWithFixture, useSessionIsLive, useSessionSummaryChunks } from '../session/useSession'
import { useZeroSessionRuntime, useZeroSessionSource } from '../session/useSessionCollection'
import { useLatestRef } from '~/interface/tm/useStableCallback'
import { uiState } from '~/interface/tm/uiState'
import { useZeroMachines } from '../workspace/useWorkspace'
import { useSelectedMessageWindow } from '../session/useSelectedMessageWindow'
import { useSelectedMessageTimelineBridge } from '../session/useSelectedMessageTimelineBridge'
import { useSessionSnapshotCache } from '../session/useSessionSnapshotCache'
import { schedulePhoneChatCard, releasePhoneChatRead, usePhoneChatRead } from '~/interface/tm/mobile/mobileChatOpenIntent'
import type { SessionRow } from './zeroSchema'
import type {
  ConnectionStatus,
  TeamMachineConnection,
  TeamMachineViewModel,
} from './types'
import {
  fixtureModelSync,
  fixtureModelForScenario,
} from './storeModel'
import { applyFrames } from './wsModel'
import { useFixtureLiveFeed } from './fixtureLive'
import { DEMO_ACTIVITY_LIMIT } from './demoFixture'
import { conversationSubscriptionSinceSeq } from './streamingSubscriptionModel'
import {
  isBenignZeroTransportError,
  isZeroMutationSchemaDriftError,
  isZeroClientStateLostError,
  sendFailureMessage,
} from '../session/sendModel'
import {
  EMPTY_MODEL,
  cloneModel,
  closeWsAfterOpen,
  dropPendingSessionDrafts,
  dropSessionDraft,
  normalizeSelectedSessionId,
} from './storeRuntime'
import { recordDiagnosticEvent, secretPresence } from './diagnostics'
import { handleTeamMachineAlertFrame } from '~/interface/platform/alertDelivery'
import {
  DEFAULT_SPEECH_CONFIG,
  type TeamMachineSpeechConfig,
} from './spawnModel'
import { useTeamMachineActions } from './useTeamMachineActions'
import { acknowledgePendingSessions, sessionsWithPendingLaunches, usePendingSessionLaunches } from './pendingSessionLaunch'
import { useTerminalInputController } from './useTerminalInputController'
import {
  cloudConnectionMode,
  cloudTransportStatus,
  activeCloudBootstrapMachineID,
  activeCloudFleetMachineIDs,
  subscribeCloudConnectionMode,
  subscribeCloudTransportStatus,
} from './cloud/cloudConnectionRuntime'
import { useSessionContextLoader } from '../session/useSessionContextLoader'
import { useTeamMachineLivenessPoll } from './useTeamMachineLivenessPoll'
import { useTeamMachineConnectionRuntime } from './useTeamMachineConnectionRuntime'
import {
  useSelectedMessageQueryDiagnostics,
  useTeamMachineDiagnostics,
  type SelectedMessageDiagnosticSnapshot,
} from './useTeamMachineDiagnostics'
import { useZeroReadState } from './zero/zeroReadState'
import { isLive as isLiveSession } from './sessionView'
import { useConformanceScenario, useFixtureRows } from './conformanceScenarioContext'
import {
  ALLOW_FIXTURE,
  DEMO_FIXTURE,
  FIXTURE_ONLY,
  MESSAGE_MAX,
  SESSION_SNAPSHOT_THROTTLE_MS,
  WS_BACKGROUND_FRAME_FLUSH_MS,
  WS_FRAME_FLUSH_MS,
  type DefaultChatTarget,
  type UseTeamMachineOptions,
} from './storeConfig'
import { useFeedHistoryConfig } from '~/interface/tm/mobile/feedHistoryPref'

// the last synced speech config, so dictation and its model warm-up pick the chosen
// engine at launch instead of waiting for the machine row to sync
const savedSpeechConfig = uiState<TeamMachineSpeechConfig>(
  'speechConfig',
  DEFAULT_SPEECH_CONFIG,
  (stored): stored is TeamMachineSpeechConfig =>
    typeof stored === 'object' && stored !== null &&
    typeof (stored as TeamMachineSpeechConfig).stt_engine === 'string' &&
    Array.isArray((stored as TeamMachineSpeechConfig).custom_dictionary),
)

function cloudFleetMachineCoverage(
  expectedMachineIds: readonly string[],
  zeroMachineIds: readonly string[],
) {
  if (expectedMachineIds.length === 0) return true
  const present = new Set(zeroMachineIds)
  return expectedMachineIds.every((machineId) => present.has(machineId))
}

class TeamMachineModelStore {
  current: TeamMachineViewModel
  private listeners = new Set<() => void>()

  constructor(initial: TeamMachineViewModel) {
    this.current = initial
  }

  set: Dispatch<SetStateAction<TeamMachineViewModel>> = (action) => {
    const next = typeof action === 'function' ? action(this.current) : action
    if (Object.is(next, this.current)) return
    this.current = next
    for (const listener of [...this.listeners]) listener()
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }
}

function selectChanges(model: TeamMachineViewModel): TeamMachineChanges {
  return {
    zeroConversationLoadedBySession: model.zeroConversationLoadedBySession,
    changedFilesBySession: model.changedFilesBySession,
    changedFilesByTree: model.changedFilesByTree,
    changedFilesLoadedByTree: model.changedFilesLoadedByTree,
    sessionGitActivityBySession: model.sessionGitActivityBySession,
  }
}

function sameChanges(a: TeamMachineChanges, b: TeamMachineChanges) {
  return (
    a.zeroConversationLoadedBySession === b.zeroConversationLoadedBySession &&
    a.changedFilesBySession === b.changedFilesBySession &&
    a.changedFilesByTree === b.changedFilesByTree &&
    a.changedFilesLoadedByTree === b.changedFilesLoadedByTree &&
    a.sessionGitActivityBySession === b.sessionGitActivityBySession
  )
}

function useTeamMachineStoreRuntime({
  selectedSessionId: selectedSessionIdProp,
  deferInitialLoad = false,
}: UseTeamMachineOptions = {}) {
  const renderStartedAt = performance.now()
  const conformanceScenario = useConformanceScenario()
  const fixtureRows = useFixtureRows()
  const initialConfigReady = isTeamMachineConfigHydrated()
  const [initialLoadDeferred, setInitialLoadDeferred] = useState(deferInitialLoad)
  const [configReady, setConfigReady] = useState(initialConfigReady)
  const [client, setClient] = useState(() =>
    initialConfigReady ? new TeamMachineClient() : new TeamMachineClient({ baseUrl: '' })
  )
  // keep the high-frequency view model in an external store so live WS flushes
  // and streaming chunks publish directly to detail/overview/changes child
  // providers without re-rendering TeamMachineProvider's whole runtime.
  const [modelStore] = useState(
    () => new TeamMachineModelStore(FIXTURE_ONLY ? fixtureModelSync() : cloneModel(EMPTY_MODEL)),
  )
  const setModel = modelStore.set
  const conformanceFixtureModel = useMemo(
    () => conformanceScenario ? fixtureModelForScenario(conformanceScenario) : undefined,
    [conformanceScenario],
  )
  const conformanceScenarioIdRef = useRef(conformanceScenario?.id)
  useEffect(() => {
    if (
      !conformanceScenario ||
      !conformanceFixtureModel ||
      conformanceScenarioIdRef.current === conformanceScenario.id
    ) return
    conformanceScenarioIdRef.current = conformanceScenario.id
    setModel(conformanceFixtureModel)
  }, [conformanceFixtureModel, conformanceScenario])
  const [connection, setConnectionState] = useState<TeamMachineConnection>({
    status: 'connecting',
    url: client.baseUrl,
    token: client.token,
    pin: client.pin,
  })
  // every writer goes through here. the liveness poll re-asserts "live" every few
  // seconds; a fresh but equal record would re-render every connection consumer
  // (the whole app) each time, so an equal record keeps its identity.
  const setConnection = useCallback((next: SetStateAction<TeamMachineConnection>) => {
    setConnectionState((current) => {
      const value = typeof next === 'function' ? next(current) : next
      return sameConnection(current, value) ? current : value
    })
  }, [])
  const cloudMode = useSyncExternalStore(
    subscribeCloudConnectionMode,
    cloudConnectionMode,
    cloudConnectionMode,
  )
  const cloudTransport = useSyncExternalStore(
    subscribeCloudTransportStatus,
    cloudTransportStatus,
    cloudTransportStatus,
  )
  // keep the saved daemon on a user disconnect, but suspend every read source.
  const [disconnected, setDisconnected] = useState(false)
  const zeroSchemaGate = useZeroSchemaGate()
  const gatedConnection = connectionForZeroSchemaGate(connection, zeroSchemaGate)
  const conformanceConnectionStatus: ConnectionStatus | undefined = conformanceScenario?.drive?.scenarioState === 'connection-connecting'
    ? 'connecting'
    : conformanceScenario?.drive?.scenarioState === 'connection-live' ||
        conformanceScenario?.drive?.scenarioState === 'overview-o13-dialog-defaults'
      ? 'live'
      : conformanceScenario?.drive?.scenarioState === 'connection-disconnected'
        ? 'disconnected'
        : conformanceScenario?.drive?.scenarioState === 'connection-error'
          ? 'error'
          : undefined
  const effectiveConnection = conformanceConnectionStatus
    ? {
        ...gatedConnection,
        status: conformanceConnectionStatus,
        error: conformanceConnectionStatus === 'error'
          ? 'The deterministic Team Machine connection was interrupted.'
          : undefined,
      }
    : gatedConnection
  const speechConfig = savedSpeechConfig.use()
  const [refreshToken, setRefreshToken] = useState(0)
  const [selection, setSelection] = useState({
    prop: selectedSessionIdProp,
    id: selectedSessionIdProp,
    openingPhoneChat: false,
  })
  const { id: runtimeSelectedSessionId, openingPhoneChat } = selection
  if (selection.prop !== selectedSessionIdProp) {
    setSelection({ prop: selectedSessionIdProp, id: selectedSessionIdProp, openingPhoneChat: false })
  }
  const setSelectedSessionId = useCallback((sessionId?: string, phoneChat = false) => {
    const id = sessionId || undefined
    startTransition(() => {
      setSelection((previous) =>
        previous.id === id && previous.openingPhoneChat === phoneChat
          ? previous
          : { ...previous, id, openingPhoneChat: phoneChat })
    })
  }, [])
  const roster = useRosterStore()
  const bootstrapMachineId = cloudMode === 'edge' ? activeCloudBootstrapMachineID() : undefined
  const [subscribeRuntimeRows, readRuntimeRows] = useMemo(() => {
    let input: TeamMachineRosterSlices['runtimeRows'] | undefined
    let previous: ReturnType<typeof deriveRuntimeRows> | undefined
    const read = () => {
      const rows = roster.values.runtimeRows
      if (previous && input === rows) return previous
      input = rows
      const next = deriveRuntimeRows(rows, cloudMode, bootstrapMachineId)
      if (
        previous &&
        previous.result === next.result &&
        previous.hasSessionRows === next.hasSessionRows &&
        previous.fleetComplete === next.fleetComplete &&
        previous.defaultChatEnabled === next.defaultChatEnabled &&
        previous.defaultChatSessionId === next.defaultChatSessionId &&
        previous.defaultChatAgentId === next.defaultChatAgentId &&
        (previous.speechConfig === next.speechConfig ||
          JSON.stringify(previous.speechConfig) === JSON.stringify(next.speechConfig))
      ) return previous
      return previous = next
    }
    return [roster.listenRuntimeRows, read] as const
  }, [bootstrapMachineId, cloudMode, roster])
  const {
    result: zeroSessionRowsResult,
    hasSessionRows,
    fleetComplete,
    defaultChatEnabled,
    defaultChatSessionId,
    defaultChatAgentId,
    speechConfig: projectedSpeechConfig,
  } = useSyncExternalStore(subscribeRuntimeRows, readRuntimeRows, readRuntimeRows)
  const zeroOverviewRead = useZeroReadState({
    complete: zeroSessionRowsResult?.type === 'complete' && fleetComplete,
    hasRows: false,
    awaiting: cloudTransport.mode === 'edge' && cloudTransport.syncState === 'connected',
  })
  const activeClient = client
  const activeDataMode = cloudMode
  const daemonStreamActive = !FIXTURE_ONLY && cloudMode === 'daemon'
  const zeroSessionsRead = useZeroReadState({
    complete: zeroSessionRowsResult?.type === 'complete',
    hasRows: hasSessionRows,
    awaiting:
      !FIXTURE_ONLY &&
      (effectiveConnection.status === 'connecting' || effectiveConnection.status === 'live'),
  })
  const sessionsRead = conformanceScenario?.core.sessionsRead ?? zeroSessionsRead
  const readSessionIndex = roster.readSessionIndex
  const sessionByIdRef = useMemo(
    () => ({ get current() { return readSessionIndex() } }),
    [readSessionIndex],
  )
  useEffect(() => {
    // machine rows refresh often and hand back an equal config as a new object; keep the old one so speech consumers stay put
    if (projectedSpeechConfig && JSON.stringify(savedSpeechConfig.get()) !== JSON.stringify(projectedSpeechConfig))
      savedSpeechConfig.set(projectedSpeechConfig)
  }, [projectedSpeechConfig])
  // surface any Zero mutation failure (send/answer/command/stop/summarize) to the
  // connection banner. fire-and-forget mutators never await .server, so this
  // global listener is where their errors land (see limesync observeMutation).
  useEffect(() => {
    return onMutationError((err) => {
      // zero reconnects self-heal; keep real app mutation errors visible.
      if (isZeroClientStateLostError(err)) {
        void requestZeroClientReMint('mutation-client-state-lost').then((reMintRequested) =>
          recordDiagnosticEvent('zero.client_state_lost', { reMintRequested })
        )
        return
      }
      if (isZeroMutationSchemaDriftError(err)) {
        void requestZeroClientReMint('mutation-schema-drift').then((reMintRequested) =>
          recordDiagnosticEvent('zero.mutation_schema_drift', { reMintRequested })
        )
        return
      }
      if (isBenignZeroTransportError(err)) return
      setConnection((current) => ({ ...current, error: sendFailureMessage(err) }))
    })
  }, [])
  const defaultChat = useMemo<DefaultChatTarget>(
    () => ({ enabled: defaultChatEnabled, sessionId: defaultChatSessionId, agentId: defaultChatAgentId }),
    [defaultChatEnabled, defaultChatSessionId, defaultChatAgentId],
  )
  const selectedSessionId = runtimeSelectedSessionId
  const openFullWindow = openingPhoneChat
  const selectedRef = useRef<string | undefined>(selectedSessionId)
  const selectedMessageDiagRef = useRef<SelectedMessageDiagnosticSnapshot>({
    result: undefined,
    rowsLength: 0,
  })
  const conversationActionsRef = useRef<{
    prefetchSessions: (ids: string[]) => void
    refreshSessionGitActivity: (sessionId: string, options?: { selfOnly?: boolean }) => void
    loadOlderMessages: () => void
  }>({
    prefetchSessions: () => {},
    refreshSessionGitActivity: () => {},
    loadOlderMessages: () => {},
  })
  const prefetchSessions = useCallback((ids: string[]) => {
    conversationActionsRef.current.prefetchSessions(ids)
  }, [])
  const refreshSessionGitActivity = useCallback((sessionId: string, options?: { selfOnly?: boolean }) => {
    conversationActionsRef.current.refreshSessionGitActivity(sessionId, options)
  }, [])
  const loadOlderMessages = useCallback(() => {
    conversationActionsRef.current.loadOlderMessages()
  }, [])
  const wsRef = useRef<WebSocket | null>(null)
  const subscribedSessionRef = useRef<string | undefined>(undefined)
  // coalesce web socket frames into one state update per flush.
  const pendingWsFramesRef = useRef<ApiWsEvent[]>([])
  const wsFlushTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const wsFlushUrgentRef = useRef(false)
  const hasLoadedLiveRef = useRef(false)
  const modelRef = useMemo<RefObject<TeamMachineViewModel>>(
    () => ({ get current() { return modelStore.current } }),
    [modelStore],
  )
  // CONN-8: a connection flap must not blank detail maps. clientRef tells a
  // same-daemon reconnect from a real daemon switch.
  const clientRef = useRef(client)
  // HOME-8: resolvers for in-flight manual refreshes — resolved when the overview
  // load they triggered actually settles, so pull-to-refresh tracks real
  // completion instead of a fixed timer.
  const refreshResolversRef = useRef<Array<() => void>>([])

  useEffect(() => {
    selectedRef.current = selectedSessionId
  }, [selectedSessionId])

  const knownSessionsOwnerRef = useRef<symbol | null>(null)
  knownSessionsOwnerRef.current ??= Symbol('team-machine-known-sessions')
  useLayoutEffect(() => {
    const owner = knownSessionsOwnerRef.current!
    setKnownSessions(owner, readSessionIndex)
    return () => clearKnownSessions(owner)
  }, [readSessionIndex])

  const cacheScope = useZeroCacheScope()
  useSessionSnapshotCache({
    scope: cacheScope,
    selectedSessionId,
    modelStore,
    hasSessionRows,
    sessionByIdRef,
    setModel,
    throttleMs: SESSION_SNAPSHOT_THROTTLE_MS,
  })

  useEffect(() => {
    clientRef.current = client
  }, [client])

  useEffect(() => {
    if (configReady) return
    let cancelled = false
    hydrateTeamMachineConfig().then(() => {
      if (cancelled) return
      const nextClient = new TeamMachineClient()
      recordDiagnosticEvent('config.hydrated', {
        url: nextClient.baseUrl,
        token: secretPresence(nextClient.token),
        pin: secretPresence(nextClient.pin),
      })
      setConfigReady(true)
      setConnection({
        status: 'connecting',
        url: nextClient.baseUrl,
        token: nextClient.token,
        pin: nextClient.pin,
      })
      setClient(nextClient)
    })
    return () => {
      cancelled = true
    }
  }, [])

  const sendWs = useCallback((obj: unknown) => {
    const ws = wsRef.current
    if (ws?.readyState !== WebSocket.OPEN) return false
    ws.send(JSON.stringify(obj))
    return true
  }, [])
  const closeWs = useCallback(() => {
    wsRef.current?.close()
  }, [])
  const postTerminalInput = useCallback(
    (sessionID: string, bytesB64: string) => clientRef.current.terminalInput(sessionID, bytesB64),
    []
  )
  const {
    dropTerminalInputLane,
    flushTerminalInputs,
    handleTerminalInputControl,
    sendTerminalInput,
    sendDetachedTerminalInput,
  } = useTerminalInputController({
    send: sendWs,
    close: closeWs,
    postInput: postTerminalInput,
  })

  const discardSessionDraft = useCallback((sessionId: string | undefined) => {
    if (!sessionId) return
    pendingWsFramesRef.current = dropPendingSessionDrafts(pendingWsFramesRef.current, sessionId)
    setModel((previous) => dropSessionDraft(previous, sessionId))
  }, [])

  const syncWsSubscription = useCallback(
    (sessionId?: string) => {
      const nextSessionId = normalizeSelectedSessionId(sessionId)
      const currentSessionId = subscribedSessionRef.current
      if (currentSessionId === nextSessionId) return
      if (currentSessionId) {
        discardSessionDraft(currentSessionId)
        sendWs({ op: 'unsubscribe', session: currentSessionId })
        subscribedSessionRef.current = undefined
      }
      if (nextSessionId) {
        // NEVER subscribe before the Zero conversation cursor has settled: the daemon
        // answers a fresh subscribe by replaying every events.jsonl row past
        // since_seq as INDIVIDUAL frames (serve.rs replay_existing). With no
        // snapshot the cursor is 0, so a heavy session replays thousands of frames
        // — measured 1931 on a real soot session, each a setModel + O(timeline)
        // re-derive: the multi-second select hang.
        //
        // The old summary/context gate made this path wait behind transcript,
        // diff, and git attribution work even though the replay cursor lives in
        // the pure-Zero conversation below. Only that cursor is load-bearing.
        const replayCursor =
          modelRef.current.conversationReplayCursorBySession[nextSessionId]
        const timelineNextSeq =
          modelRef.current.timelineNextSeqBySession[nextSessionId] ?? 0
        const hasTimeline =
          timelineNextSeq > 0 ||
          (modelRef.current.timelineBySession[nextSessionId]?.length ?? 0) > 0
        const startedAtMs = sessionByIdRef.current.get(nextSessionId)?.started_at_ms
        const plannedSinceSeq = conversationSubscriptionSinceSeq({
          replayCursor,
          timelineNextSeq,
          hasTimeline,
          startedAtMs,
        })
        if (plannedSinceSeq === undefined) return
        // resume the live stream from the Zero conversation cursor we already have,
        // so the replay only carries the rows we're missing.
        if (sendWs({ op: 'subscribe', skip_summary_replay: true, session: nextSessionId, since_seq: plannedSinceSeq, summary_only: false })) {
          subscribedSessionRef.current = nextSessionId
        }
      }
    },
    [discardSessionDraft, sendWs]
  )

  const probeLiveness = useTeamMachineLivenessPoll({
    fixtureOnly: FIXTURE_ONLY,
    fixtureModelOverride: conformanceFixtureModel,
    allowFixture: ALLOW_FIXTURE,
    initialLoadDeferred,
    configReady,
    disconnected,
    client: activeClient,
    refreshToken,
    cloudMode,
    cloudSyncState: cloudTransport.syncState,
    zeroOverviewComplete: zeroOverviewRead === 'ready',
    hasSessionRows,
    setModel,
    setConnection,
    hasLoadedLiveRef,
    refreshResolversRef,
  })

  function applyWsFrame(frame: ApiWsEvent, batchStreaming = false) {
    // apply a replay batch in one update. frames targeting the selected session
    // flush promptly; background-only fleet frames coalesce at a calmer cadence
    // so live activity stays current without driving a 31 Hz root commit storm.
    pendingWsFramesRef.current.push(frame)
    const selectedId = selectedRef.current
    const frameSessionId = (frame as { session_id?: string }).session_id
    const forSelected = !!selectedId && frameSessionId === selectedId
    if (wsFlushTimerRef.current !== undefined) {
      if (forSelected && !wsFlushUrgentRef.current) {
        clearTimeout(wsFlushTimerRef.current)
        wsFlushUrgentRef.current = true
        wsFlushTimerRef.current = setTimeout(() => {
          wsFlushTimerRef.current = undefined
          wsFlushUrgentRef.current = false
          flushWsFrames()
        }, WS_FRAME_FLUSH_MS)
      }
      return
    }
    wsFlushUrgentRef.current = forSelected
    const delayMs = forSelected ? WS_FRAME_FLUSH_MS : WS_BACKGROUND_FRAME_FLUSH_MS
    wsFlushTimerRef.current = setTimeout(() => {
      wsFlushTimerRef.current = undefined
      wsFlushUrgentRef.current = false
      flushWsFrames()
    }, delayMs)
    // show the first live snapshot immediately and batch subsequent frames in arrival order.
    if (
      !batchStreaming &&
      frame.type === 'activity.assistant_message' &&
      frame.is_streaming &&
      !modelRef.current.streamingBySession[frame.session_id]
    ) {
      flushWsFrames()
    }
  }

  function flushWsFrames() {
    const frames = pendingWsFramesRef.current
    if (!frames.length) return
    pendingWsFramesRef.current = []
    setModel((previous) => applyFrames(
      previous, frames, sessionByIdRef.current, DEMO_FIXTURE ? DEMO_ACTIVITY_LIMIT : undefined,
    ))
  }

  // a fixture perf build feeds its live load through the socket's own handler
  const applyWsFrameRef = useRef(applyWsFrame)
  useEffect(() => {
    applyWsFrameRef.current = applyWsFrame
  })
  const onSessionFrame = useCallback((frame: ApiWsEvent) => applyWsFrameRef.current(frame), [])
  const emitFixtureFrames = useCallback((frames: ApiWsEvent[]) => {
    for (const frame of frames) applyWsFrameRef.current(frame, !!DEMO_FIXTURE)
  }, [])
  useFixtureLiveFeed({ selectedSessionId, modelRef, setModel, emitFrames: emitFixtureFrames })

  useEffect(() => {
    if (connection.status !== 'live' || !daemonStreamActive) return

    let closed = false
    let ws: WebSocket | null = null
    let retry: ReturnType<typeof setTimeout> | undefined
    let probeTimer: ReturnType<typeof setTimeout> | undefined
    const retryMs = 1500

    function connect() {
      const socket = new WebSocket(activeClient.wsUrl())
      let openedAt: number | undefined
      ws = socket
      wsRef.current = socket

      socket.onopen = () => {
        if (closed) return
        openedAt = performance.now()
        if (probeTimer !== undefined) {
          clearTimeout(probeTimer)
          probeTimer = undefined
        }
        recordDiagnosticEvent('ws.open', { baseUrl: activeClient.baseUrl })
        setConnection((c) => ({
          status: 'live',
          url: activeClient.baseUrl,
          token: activeClient.token,
          pin: activeClient.pin,
          // owned by the connection runtime; carried, never re-derived here.
          scopeWarning: c.scopeWarning,
        }))
        syncWsSubscription(selectedRef.current)
        flushTerminalInputs()
      }

      socket.onmessage = (event) => {
        try {
          if (wsRef.current !== socket) return
          const frame = JSON.parse(event.data) as ApiWsEvent
          if (frame.type === 'activity.assistant_message' && frame.is_streaming &&
              frame.session_id !== subscribedSessionRef.current) return
          if (handleTerminalInputControl(frame as unknown as Record<string, unknown>)) return
          handleTeamMachineAlertFrame(frame)
          applyWsFrame(frame)
        } catch {
          // ignore malformed frames; the daemon also sends notices for wire drift.
        }
      }

      socket.onerror = () => {
        recordDiagnosticEvent('ws.error', { baseUrl: activeClient.baseUrl })
      }

      socket.onclose = (event) => {
        // only the socket that still owns the connection may touch any of this.
        // a stale socket closing after a newer connect took over would erase
        // the live socket's subscription and warm-attach state, and would start
        // a second reconnect loop: against an unreachable daemon every round
        // then doubles the loops until the app is doing nothing else.
        if (wsRef.current !== socket) return
        wsRef.current = null
        const currentSessionId = subscribedSessionRef.current
        subscribedSessionRef.current = undefined
        discardSessionDraft(currentSessionId)
        if (closed) return
        recordDiagnosticEvent('ws.close', {
          baseUrl: activeClient.baseUrl,
          code: event.code,
          reason: event.reason,
          wasClean: event.wasClean,
        })
        // probe a dead tunnel only if the stream hasn't recovered.
        probeTimer ??= setTimeout(() => {
          probeTimer = undefined
          if (!closed) probeLiveness()
        }, 1000)
        // reconnect a lost stream on wake without speeding up repeated failures.
        const stable = openedAt !== undefined && performance.now() - openedAt >= retryMs
        retry = setTimeout(connect, stable && !event.wasClean ? 0 : retryMs)
      }
    }

    connect()

    return () => {
      closed = true
      if (retry) clearTimeout(retry)
      if (probeTimer) clearTimeout(probeTimer)
      const currentSessionId = subscribedSessionRef.current
      if (currentSessionId && ws?.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ op: 'unsubscribe', session: currentSessionId }))
      }
      subscribedSessionRef.current = undefined
      discardSessionDraft(currentSessionId)
      if (wsRef.current === ws) wsRef.current = null
      closeWsAfterOpen(ws)
    }
  }, [
    activeClient,
    connection.status,
    daemonStreamActive,
    discardSessionDraft,
    flushTerminalInputs,
    handleTerminalInputControl,
    probeLiveness,
    syncWsSubscription,
  ])

  useEffect(() => {
    if (!selectedSessionId || connection.status !== 'live' || !daemonStreamActive) return
    const id = normalizeSelectedSessionId(selectedSessionId)
    if (!id) return
    const replayReady = () => modelStore.current.conversationReplayCursorBySession[id] !== undefined
    let ready = replayReady()
    let active = true
    const unsubscribe = modelStore.subscribe(() => {
      const next = replayReady()
      if (next === ready) return
      ready = next
      queueMicrotask(() => {
        if (active) syncWsSubscription(selectedSessionId)
      })
    })
    syncWsSubscription(selectedSessionId)
    return () => {
      active = false
      unsubscribe()
    }
  }, [connection.status, daemonStreamActive, modelStore, selectedSessionId, syncWsSubscription])


  const {
    sendMessageToSession,
    sendToSession,
    sendReply,
    resendMessage,
    discardMessage,
    answerSession,
    stopSession,
    resolveClosedSessionParent,
    restartSession,
    resumeSession,
    detachSession,
    pauseSession,
    interruptSession,
    setSessionThrottle,
    setSessionRestartPolicy,
    setSessionFinalUpdates,
    refreshAccountUsage,
    setAccountPaused,
    setAccountDisabledAgents,
    organizeSession,
    moveSessionToMachine,
    renameSession,
    respawnSession,
    updateSessionSettings,
    spawnSessionInTree,
    createLaunchWorktree,
    startWorkflow,
    getWorkflowRun,
    runWidgetAction,
    spawnSiblingSession,
    spawnChildSession,
    fetchHandoffPrompt,
    handoffReplaceSession,
    saveSpeechConfig,
    appendFleetPolicy,
    transcribeVoice,
    scanLocalServers,
  } = useTeamMachineActions({
    client: activeClient,
    modelRef,
    sessionByIdRef,
    setModel,
    setSpeechConfig: savedSpeechConfig.set,
    dropTerminalInputLane,
  })

  const {
    configureConnection,
    disconnect,
    releaseInitialLoad,
    refresh,
    reconnect,
    refreshConnectionProfile,
  } = useTeamMachineConnectionRuntime({
    client,
    connection,
    configReady,
    disconnected,
    setInitialLoadDeferred,
    setConfigReady,
    setDisconnected,
    setClient,
    setConnection,
    setModel,
    setRefreshToken,
    clientRef,
    hasLoadedLiveRef,
    subscribedSessionRef,
    pendingWsFramesRef,
    wsFlushTimerRef,
    wsRef,
    refreshResolversRef,
  })

  const diagnostics = useTeamMachineDiagnostics({
    fixtureOnly: FIXTURE_ONLY,
    fixtureAllowed: ALLOW_FIXTURE,
    configReady,
    initialLoadDeferred,
    disconnected,
    connection,
    zeroSessionRowsResult,
    selectedMessageDiagRef,
    selectedSessionId,
    overviewRowsSource: fixtureRows ? 'fixture' : 'zero',
    hasSessionRows,
    readOverviewRows: roster.readOverviewRows,
  })

  const speech = useMemo(
    () => ({
      speechConfig,
      saveSpeechConfig,
    }),
    [saveSpeechConfig, speechConfig]
  )

  const connectionDiagnostics = useMemo(
    () => ({
      connection: effectiveConnection,
      diagnostics,
      get version() { return modelStore.current.version },
    }),
    [effectiveConnection, diagnostics, modelStore]
  )
  const connectionDiagnosticsRef = useLatestRef(connectionDiagnostics)
  const readDiagnostics = useCallback(() => connectionDiagnosticsRef.current, [connectionDiagnosticsRef])

  // diagnostics changes on every selected-message count or fleet session count
  // tick. keep it off connectionState so useTeamMachineConnection() consumers
  // (OverviewScreen, FocusedChat, sheets) do not re-render on chat traffic;
  // issue reporting reads the latest snapshot via readDiagnostics().
  const connectionState = useMemo(
    () => ({
      connection: effectiveConnection,
      readDiagnostics,
      refresh,
      reconnect,
      refreshConnectionProfile,
      scanLocalServers,
      configureConnection,
      disconnect,
      releaseInitialLoad,
    }),
    [
      effectiveConnection,
      readDiagnostics,
      refresh,
      reconnect,
      refreshConnectionProfile,
      scanLocalServers,
      configureConnection,
      disconnect,
      releaseInitialLoad,
    ]
  )

  const overview = useMemo(
    () => ({
      sessionsRead,
      defaultChat,
    }),
    [sessionsRead, defaultChat]
  )

  const commands = useMemo(
    () => ({
      sendMessageToSession,
      sendToSession,
      sendReply,
      resendMessage,
      discardMessage,
      answerSession,
      stopSession,
      resolveClosedSessionParent,
      restartSession,
      resumeSession,
      detachSession,
      pauseSession,
      interruptSession,
      setSessionThrottle,
      setSessionRestartPolicy,
      setSessionFinalUpdates,
      refreshAccountUsage,
      setAccountPaused,
      setAccountDisabledAgents,
      organizeSession,
      moveSessionToMachine,
      renameSession,
      respawnSession,
      updateSessionSettings,
      spawnSessionInTree,
      createLaunchWorktree,
      startWorkflow,
      getWorkflowRun,
      runWidgetAction,
      spawnSiblingSession,
      spawnChildSession,
      fetchHandoffPrompt,
      handoffReplaceSession,
      appendFleetPolicy,
      sendTerminalInput,
      sendDetachedTerminalInput,
      transcribeVoice,
      setSelectedSessionId,
      prefetchSessions,
      refreshSessionGitActivity,
      loadOlderMessages,
    }),
    [
      sendMessageToSession,
      sendToSession,
      sendReply,
      resendMessage,
      discardMessage,
      answerSession,
      stopSession,
      resolveClosedSessionParent,
      restartSession,
      resumeSession,
      detachSession,
      pauseSession,
      interruptSession,
      setSessionThrottle,
      setSessionRestartPolicy,
      setSessionFinalUpdates,
      refreshAccountUsage,
      setAccountPaused,
      setAccountDisabledAgents,
      organizeSession,
      moveSessionToMachine,
      renameSession,
      respawnSession,
      updateSessionSettings,
      spawnSessionInTree,
      createLaunchWorktree,
      startWorkflow,
      getWorkflowRun,
      runWidgetAction,
      spawnSiblingSession,
      spawnChildSession,
      fetchHandoffPrompt,
      handoffReplaceSession,
      appendFleetPolicy,
      sendTerminalInput,
      sendDetachedTerminalInput,
      transcribeVoice,
      setSelectedSessionId,
      prefetchSessions,
      refreshSessionGitActivity,
      loadOlderMessages,
    ]
  )

  const conversationRuntime = useMemo(
    () => ({
      client: activeClient,
      cloudMode: activeDataMode,
      connectionStatus: connection.status,
      onSessionFrame,
      selectedSessionId,
      openFullWindow,
      zeroSessionRowsResult,
      roster,
      readSessionIndex,
      setModel,
      modelStore,
      sessionByIdRef,
      selectedMessageDiagRef,
      conversationActionsRef,
    }),
    [
      activeClient,
      activeDataMode,
      connection.status,
      onSessionFrame,
      modelStore,
      openFullWindow,
      readSessionIndex,
      selectedSessionId,
      sessionByIdRef,
      roster,
      setModel,
      zeroSessionRowsResult,
    ],
  )

  if (selectedSessionId) {
    markChatMilestone(selectedSessionId, 'storeStart', renderStartedAt)
    markChatMilestone(selectedSessionId, 'storeEnd')
  }
  useLayoutEffect(() => {
    if (!selectedSessionId) return
    markChatMilestone(selectedSessionId, 'storeCommit')
    const checkRows = () => {
      if (modelStore.current.activityBySession[selectedSessionId]?.length) {
        markChatMilestone(selectedSessionId, 'rows')
        return true
      }
      return false
    }
    if (checkRows()) return
    const unsubscribe = modelStore.subscribe(() => {
      if (checkRows()) unsubscribe()
    })
    return unsubscribe
  }, [modelStore, selectedSessionId])
  return {
    modelStore,
    speech,
    connectionState,
    overview,
    commands,
    conversationRuntime,
  }
}

// ── shared store for multi-screen shells ─────────────────────────────────────
// useTeamMachineStoreRuntime() builds a whole store: an TeamMachineClient, a websocket, and the
// REST poll loops. a single-surface shell (web/desktop ControlRoom) calls it once
// through TeamMachineProvider. the iOS shell is a navigation STACK that keeps the
// home screen, the pushed session terminal, AND settings mounted simultaneously,
// so those routes also share ONE provider.
//
// SPLIT CONTEXT: the store is provided through narrow lanes. Raw Zero rows are
// read directly by feature hooks near the leaf. `overview` carries the default chat
// state plus the throttled overview activity. `detail` carries high-frequency
// per-session terminal/streaming/chat maps. `changes`, `speech`, `commands`,
// `conversation`, and `connection` keep their lifecycles independent.
export type TeamMachineDetail = Pick<
  TeamMachineViewModel,
  | 'streamingBySession'
  | 'turnEndBySession'
  | 'activityBySession'
  | 'timelineBySession'
  | 'timelineNextSeqBySession'
  | 'messagesBySession'
  | 'sessionContextLoadedBySession'
>
export type TeamMachineSpeech = ReturnType<typeof useTeamMachineStoreRuntime>['speech']
type TeamMachineChanges = Pick<
  TeamMachineViewModel,
  | 'zeroConversationLoadedBySession'
  | 'changedFilesBySession'
  | 'changedFilesByTree'
  | 'changedFilesLoadedByTree'
  | 'sessionGitActivityBySession'
>
export type TeamMachineConnectionState = ReturnType<typeof useTeamMachineStoreRuntime>['connectionState']
export type TeamMachineConnectionDiagnostics = ReturnType<
  ReturnType<typeof useTeamMachineStoreRuntime>['connectionState']['readDiagnostics']
>
export type TeamMachineDefaultChat = DefaultChatTarget
export type TeamMachineSessionsRead = ReturnType<typeof useTeamMachineStoreRuntime>['overview']['sessionsRead']
export type TeamMachineSessions = ReturnType<typeof sessionsWithFixture>
type OverviewRowSources = ReturnType<typeof useTeamMachineOverviewRowSources>
export type TeamMachineOverviewRows = OverviewRowSources & { sessionRows: readonly SessionRow[] }
export type TeamMachineBoardRows = Pick<
  TeamMachineOverviewRows,
  'sessionRows' | 'projectRows' | 'worktreeRows' | 'machineRows'
>
export type TeamMachineTreeChanges = Pick<TeamMachineChanges, 'changedFilesByTree' | 'changedFilesLoadedByTree'>
export type TeamMachineConversationLoadState = Pick<TeamMachineChanges, 'zeroConversationLoadedBySession'>
export type TeamMachineSessionGitChanges = Pick<
  TeamMachineChanges,
  'changedFilesBySession' | 'sessionGitActivityBySession'
>
export type TeamMachineCommands = ReturnType<typeof useTeamMachineStoreRuntime>['commands']
export type TeamMachineConversation = {
  conversationSessionId: string | undefined
  initialWindowReady: boolean
  immediateActivity?: TeamMachineDetail['activityBySession'][string]
  immediateLoaded?: boolean
  conversationHasMore: boolean
  conversationLoadingOlder: boolean
  loadOlderMessages: () => void
}
type TeamMachineConversationRuntime = ReturnType<typeof useTeamMachineStoreRuntime>['conversationRuntime']

export type SessionMentionRow = {
  id: string
  slug?: string | null
  live: boolean
}

type TeamMachineSlices = {
  speech: TeamMachineSpeech
  speechConfig: TeamMachineSpeechConfig
  connectionState: TeamMachineConnectionState
  connection: TeamMachineConnection
  sessionsRead: TeamMachineSessionsRead
  defaultChat: DefaultChatTarget
  commands: TeamMachineCommands
}
type TeamMachineSliceKey = keyof TeamMachineSlices

type TeamMachineChangesSlices = {
  treeChanges: TeamMachineTreeChanges
  conversationLoadState: TeamMachineConversationLoadState
  sessionGitChanges: TeamMachineSessionGitChanges
}
type TeamMachineChangesSliceKey = keyof TeamMachineChangesSlices

const TeamMachineStoreContext = createSliceStoreContext<TeamMachineSlices>()
const TeamMachineModelStoreContext = createContext<TeamMachineModelStore | null>(null)
const TeamMachineChangesContext = createSliceStoreContext<TeamMachineChangesSlices>()
const TeamMachineConversationContext = createSliceStoreContext<{ conversation: TeamMachineConversation }>()

type ConversationWindowRuntime = Pick<
  TeamMachineConversationRuntime,
  'cloudMode' | 'onSessionFrame' | 'setModel' | 'modelStore' | 'readSessionIndex'
>
const ConversationWindowRuntimeContext = createContext<ConversationWindowRuntime | null>(null)

// one session's message window bridged into the shared model: the selected chat
// and every other visible chat pane each own one.
function useConversationWindow({
  sessionId,
  liveSessionId,
  opening,
  cloudMode,
  onSessionFrame,
  setModel,
  modelStore,
  readSessionIndex,
}: ConversationWindowRuntime & { sessionId?: string; liveSessionId?: string; opening: boolean }) {
  const feedHistory = useFeedHistoryConfig()
  const edgeSessionId = cloudMode === 'edge' ? liveSessionId : undefined
  const sessionIsLive = useSessionIsLive(edgeSessionId)
  const streamActive = sessionIsLive ?? (
    edgeSessionId
      ? (() => {
          const row = readSessionIndex().get(edgeSessionId)
          return row ? isLiveSession(row) : false
        })()
      : false
  )
  const messages = useSelectedMessageWindow({
    onSessionFrame,
    selectedSessionId: sessionId,
    fixtureOnly: FIXTURE_ONLY,
    edgeMode: cloudMode === 'edge',
    streamActive,
    pageSize: feedHistory.page,
    cachedRows: sessionId ? modelStore.current.timelineBySession[sessionId]?.length ?? 0 : 0,
    maxRows: MESSAGE_MAX,
    opening,
  })
  const hasRetainedRows = useModelStoreSelectorImpl(modelStore, useCallback(
    (model: TeamMachineViewModel) => !!sessionId &&
      (model.activityBySession[sessionId]?.some((item) => item.seq != null && !item.streaming) ?? false),
    [sessionId],
  ), Object.is)
  const bridge = useSelectedMessageTimelineBridge({
    fixtureOnly: FIXTURE_ONLY,
    selectedSessionId: sessionId,
    selectedTimelineEntries: messages.entries,
    selectedTimelineResult: messages.result,
    snapshotNextSeq: messages.nextSeq,
    setModel,
    requireInitialWindow: opening,
  })
  const { hasMore: conversationHasMore, loadingOlder: conversationLoadingOlder, loadOlder: loadOlderMessages } = messages
  const { immediateActivity, immediateLoaded } = bridge
  const initialWindowReady = bridge.initialWindowReady || hasRetainedRows
  const conversationSessionId = liveSessionId
  const conversation = useMemo<TeamMachineConversation>(
    () => ({
      conversationSessionId,
      initialWindowReady,
      immediateActivity,
      immediateLoaded,
      conversationHasMore,
      conversationLoadingOlder,
      loadOlderMessages,
    }),
    [
      conversationHasMore,
      conversationLoadingOlder,
      conversationSessionId,
      immediateActivity,
      immediateLoaded,
      initialWindowReady,
      loadOlderMessages,
    ],
  )
  return { entries: messages.entries, result: messages.result, conversation }
}

// selection can move ahead of the route. keep the pane mounted while its window changes owners.
export const PaneConversationProvider = memo(function PaneConversationProvider({
  sessionId,
  children,
}: {
  sessionId: string
  children: ReactNode
}) {
  const runtime = useContext(ConversationWindowRuntimeContext)
  if (!runtime) throw new Error('PaneConversationProvider must be used within an <TeamMachineProvider>')
  const root = useTeamMachineConversation()
  const paneId = root.conversationSessionId === sessionId ? undefined : sessionId
  const pane = useConversationWindow({ ...runtime, sessionId: paneId, liveSessionId: paneId, opening: true })
  const conversation = paneId ? pane.conversation : root
  const store = usePublishedSliceStore(useMemo(() => ({ conversation }), [conversation]))
  return (
    <TeamMachineConversationContext.Provider value={store}>
      {children}
    </TeamMachineConversationContext.Provider>
  )
})

// isolate selected-session Zero message/summary/session subscriptions in a
// memoized child provider so live open-chat traffic does not re-render
// TeamMachineProvider's whole runtime.
const TeamMachineConversationProvider = memo(function TeamMachineConversationProvider({
  runtime,
  children,
}: {
  runtime: TeamMachineConversationRuntime
  children: ReactNode
}) {
  const {
    client,
    cloudMode,
    connectionStatus,
    onSessionFrame,
    selectedSessionId,
    openFullWindow,
    zeroSessionRowsResult,
    roster,
    readSessionIndex,
    setModel,
    modelStore,
    sessionByIdRef,
    selectedMessageDiagRef,
    conversationActionsRef,
  } = runtime
  const phoneChatRead = usePhoneChatRead()
  const readSessionId = phoneChatRead?.sessionId ?? selectedSessionId
  // the press can populate the cache before the chat becomes the conversation.
  const conversationSessionId = phoneChatRead && !phoneChatRead.opening ? undefined : readSessionId
  const prepareInitialWindow = openFullWindow || !!phoneChatRead
  const zeroSummaryChunks = useSessionSummaryChunks(selectedSessionId)
  const summaryChunksBySession = useMemo(
    () => new Map(selectedSessionId ? [[selectedSessionId, zeroSummaryChunks.rows]] : []),
    [selectedSessionId, zeroSummaryChunks.rows],
  )
  const {
    entries: selectedTimelineEntries,
    result: selectedMessageResult,
    conversation,
  } = useConversationWindow({
    sessionId: readSessionId,
    liveSessionId: conversationSessionId,
    opening: prepareInitialWindow,
    cloudMode,
    onSessionFrame,
    setModel,
    modelStore,
    readSessionIndex,
  })
  const { initialWindowReady, loadOlderMessages } = conversation
  useLayoutEffect(() => {
    if (initialWindowReady && phoneChatRead && !phoneChatRead.opening) return schedulePhoneChatCard(phoneChatRead)
  }, [initialWindowReady, phoneChatRead])
  const { prefetchSessions, refreshSessionGitActivity } = useSessionContextLoader({
    client,
    cloudMode,
    connectionStatus,
    selectedSessionId,
    setModel,
    sessionByIdRef,
    summaryChunksBySession,
  })
  useLayoutEffect(() => {
    selectedMessageDiagRef.current = {
      result: selectedMessageResult,
      rowsLength: selectedTimelineEntries.length,
    }
    // publishing rows in the passive phase can finish the open before query diagnostics run.
    if (conversationSessionId) {
      markChatMilestone(conversationSessionId, 'selected')
      if (selectedMessageResult?.type === 'complete') markChatMilestone(conversationSessionId, 'complete')
    }
  }, [conversationSessionId, selectedMessageDiagRef, selectedMessageResult, selectedTimelineEntries.length])
  useLayoutEffect(() => {
    conversationActionsRef.current = {
      prefetchSessions,
      refreshSessionGitActivity,
      loadOlderMessages,
    }
  }, [
    conversationActionsRef,
    loadOlderMessages,
    prefetchSessions,
    refreshSessionGitActivity,
  ])
  useSelectedMessageQueryDiagnostics({
    zeroSessionRowsResult,
    zeroSelectedMessageResult: selectedMessageResult,
    selectedSessionId: conversationSessionId,
    readSessionRowsLength: roster.readSessionRowsLength,
    hasSessionRows: roster.values.runtimeRows.hasSessionRows,
    selectedMessageRowsLength: selectedTimelineEntries.length,
  })
  const slices = useMemo(() => ({ conversation }), [conversation])
  const store = usePublishedSliceStore(slices)
  useLayoutEffect(() => {
    if (phoneChatRead?.opening && openFullWindow && selectedSessionId === phoneChatRead.sessionId) {
      releasePhoneChatRead(phoneChatRead)
    }
  }, [openFullWindow, phoneChatRead, selectedSessionId])
  const windowRuntime = useMemo<ConversationWindowRuntime>(
    () => ({ cloudMode, onSessionFrame, setModel, modelStore, readSessionIndex }),
    [cloudMode, modelStore, onSessionFrame, readSessionIndex, setModel],
  )
  return (
    <ConversationWindowRuntimeContext.Provider value={windowRuntime}>
      <TeamMachineConversationContext.Provider value={store}>
        {children}
      </TeamMachineConversationContext.Provider>
    </ConversationWindowRuntimeContext.Provider>
  )
})

const TeamMachineChangesProvider = memo(function TeamMachineChangesProvider({
  modelStore,
  children,
}: {
  modelStore: TeamMachineModelStore
  children: ReactNode
}) {
  const [changes, setChanges] = useState<TeamMachineChanges>(() => selectChanges(modelStore.current))
  useLayoutEffect(() => {
    let last = selectChanges(modelStore.current)
    setChanges((prev) => (sameChanges(prev, last) ? prev : last))
    const sync = () => {
      const next = selectChanges(modelStore.current)
      if (sameChanges(last, next)) return
      last = next
      if (concurrentStoreUpdates) startTransition(() => setChanges(next))
      else setChanges(next)
    }
    return modelStore.subscribe(sync)
  }, [modelStore])
  const treeChanges = useMemo<TeamMachineTreeChanges>(
    () => ({
      changedFilesByTree: changes.changedFilesByTree,
      changedFilesLoadedByTree: changes.changedFilesLoadedByTree,
    }),
    [changes.changedFilesByTree, changes.changedFilesLoadedByTree]
  )
  const conversationLoadState = useMemo<TeamMachineConversationLoadState>(
    () => ({ zeroConversationLoadedBySession: changes.zeroConversationLoadedBySession }),
    [changes.zeroConversationLoadedBySession]
  )
  const sessionGitChanges = useMemo<TeamMachineSessionGitChanges>(
    () => ({
      changedFilesBySession: changes.changedFilesBySession,
      sessionGitActivityBySession: changes.sessionGitActivityBySession,
    }),
    [changes.changedFilesBySession, changes.sessionGitActivityBySession],
  )
  const slices = useMemo<TeamMachineChangesSlices>(
    () => ({ treeChanges, conversationLoadState, sessionGitChanges }),
    [treeChanges, conversationLoadState, sessionGitChanges],
  )
  const store = usePublishedSliceStore(slices)
  return <TeamMachineChangesContext.Provider value={store}>{children}</TeamMachineChangesContext.Provider>
})

function useTeamMachineSlice<K extends TeamMachineSliceKey>(key: K, hookName: string): TeamMachineSlices[K] {
  return useSlice(TeamMachineStoreContext, key, `${hookName} must be used within an <TeamMachineProvider>`)
}

function useTeamMachineChangesSlice<K extends TeamMachineChangesSliceKey>(
  key: K,
  hookName: string,
): TeamMachineChangesSlices[K] {
  return useSlice(TeamMachineChangesContext, key, `${hookName} must be used within an <TeamMachineProvider>`)
}

export const TeamMachineProvider = memo(function TeamMachineProvider({
  children,
  selectedSessionId,
  deferInitialLoad,
}: UseTeamMachineOptions & { children: ReactNode }) {
  const scope = useZeroCacheScope()
  return (
    <TeamMachineRosterProvider key={scope ?? null}>
      <TeamMachineRuntimeProvider selectedSessionId={selectedSessionId} deferInitialLoad={deferInitialLoad}>
        <MachineInvitationListener />
        {children}
      </TeamMachineRuntimeProvider>
    </TeamMachineRosterProvider>
  )
})

const TeamMachineRuntimeProvider = memo(function TeamMachineRuntimeProvider({
  children,
  selectedSessionId,
  deferInitialLoad,
}: {
  children: ReactNode
  selectedSessionId?: string
  deferInitialLoad?: boolean
}) {
  const {
    modelStore,
    speech,
    connectionState,
    overview,
    commands,
    conversationRuntime,
  } = useTeamMachineStoreRuntime({
    selectedSessionId,
    deferInitialLoad,
  })
  const slices = useMemo<TeamMachineSlices>(
    () => ({
      speech,
      speechConfig: speech.speechConfig,
      connectionState,
      connection: connectionState.connection,
      sessionsRead: overview.sessionsRead,
      defaultChat: overview.defaultChat,
      commands,
    }),
    [
      commands,
      connectionState,
      overview.defaultChat,
      overview.sessionsRead,
      speech,
    ],
  )
  const store = usePublishedSliceStore(slices)
  return (
    <TeamMachineStoreContext.Provider value={store}>
      <TeamMachineConversationProvider runtime={conversationRuntime}>
        <TeamMachineModelStoreContext.Provider value={modelStore}>
          <TeamMachineChangesProvider modelStore={modelStore}>
            {children}
          </TeamMachineChangesProvider>
        </TeamMachineModelStoreContext.Provider>
      </TeamMachineConversationProvider>
    </TeamMachineStoreContext.Provider>
  )
})

type TeamMachineRosterSlices = {
  sessions: TeamMachineSessions
  mentionRows: readonly SessionMentionRow[]
  overviewRows: TeamMachineOverviewRows
  boardRows: TeamMachineBoardRows
  machineRows: TeamMachineOverviewRows['machineRows']
  runtimeRows: Pick<OverviewRowSources, 'machineRows' | 'zeroSessionRowsResult'> & {
    hasSessionRows: boolean
    fleetComplete: boolean
  }
}
class TeamMachineRosterStore extends SliceStore<TeamMachineRosterSlices> {
  private indexedRows: readonly SessionRow[] | undefined
  private index = new Map<string, SessionRow>()
  private rawIndexedRows: readonly SessionRow[] | undefined
  private rawIndex = new Map<string, SessionRow>()

  readOverviewRows = () => this.values.overviewRows
  readSessionRowsLength = () => this.values.overviewRows.sessionRows.length
  listenRuntimeRows = (listener: () => void) => this.subscribe('runtimeRows', listener)

  readSessionIndex = () => {
    const { sessionRows } = this.values.overviewRows
    if (this.rawIndexedRows !== sessionRows) {
      this.rawIndexedRows = sessionRows
      this.rawIndex = new Map(sessionRows.map((row) => [row.id, row]))
    }
    return this.rawIndex
  }


  readBoardRows = () => this.values.boardRows
  readSessions = () => this.values.sessions.rows
  readMentionRows = () => this.values.mentionRows

  readSession(id: string) {
    const { rows } = this.values.sessions
    if (this.indexedRows !== rows) {
      this.indexedRows = rows
      this.index = new Map(rows.map((row) => [row.id, row]))
    }
    return this.index.get(id)
  }
}

function deriveRuntimeRows(
  rows: TeamMachineRosterSlices['runtimeRows'],
  cloudMode: ReturnType<typeof cloudConnectionMode>,
  bootstrapMachineId: string | undefined,
) {
  const defaultChat = rows.machineRows.find((machine) => machine.coordinator_enabled)
  const { fleetComplete, hasSessionRows } = rows
  const speechMachine = cloudMode === 'edge'
    ? rows.machineRows.find((machine) => machine.machine_id === bootstrapMachineId)
    : rows.machineRows.find((machine) => machine.role === 'self')
  return {
    result: rows.zeroSessionRowsResult,
    hasSessionRows,
    fleetComplete,
    defaultChatEnabled: defaultChat?.coordinator_enabled ?? false,
    defaultChatSessionId: defaultChat?.coordinator_session_id ?? undefined,
    defaultChatAgentId: defaultChat?.coordinator_agent_id ?? undefined,
    speechConfig: speechMachine?.speech_config,
  }
}

const TeamMachineRosterContext = createContext<TeamMachineRosterStore | null>(null)
const unsubscribeNothing = () => {}

function rosterSlices(
  sources: OverviewRowSources,
  zeroSessions: ReturnType<ReturnType<typeof useZeroSessionSource>['read']>,
  fixtureRows: ReturnType<typeof useFixtureRows>,
  pending: ReturnType<typeof usePendingSessionLaunches>,
  fleetComplete: boolean,
  previous?: TeamMachineRosterSlices,
): TeamMachineRosterSlices {
  const sessionRows = fixtureRows?.sessions ?? zeroSessions.rows
  const sessions = sessionsWithPendingLaunches(sessionsWithFixture(zeroSessions, fixtureRows), pending)
  const oldOverview = previous?.overviewRows
  const overviewRows = oldOverview && oldOverview.sessionRows === sessionRows &&
    (Object.keys(sources) as (keyof OverviewRowSources)[]).every((key) => sources[key] === oldOverview[key])
    ? oldOverview
    : { ...sources, sessionRows }

  let mentionRows = previous?.mentionRows
  if (oldOverview?.sessionRows !== sessionRows && (
    !mentionRows || mentionRows.length !== sessionRows.length ||
    !mentionRows.every((entry, index) => {
      const row = sessionRows[index]!
      return entry.id === row.id && entry.slug === row.slug && entry.live === isLiveSession(row)
    })
  )) {
    mentionRows = sessionRows.map((row) => ({ id: row.id, slug: row.slug, live: isLiveSession(row) }))
  }

  const { projectRows, worktreeRows } = sources
  const oldBoard = previous?.boardRows
  const machineRows = oldOverview?.machineRows === sources.machineRows && oldBoard
    ? oldBoard.machineRows
    : oldBoard && oldBoard.machineRows.length === sources.machineRows.length &&
        oldBoard.machineRows.every((a, index) => {
          const b = sources.machineRows[index]!
          return a.machine_id === b.machine_id && a.label === b.label && a.role === b.role && a.online === b.online
        })
      ? oldBoard.machineRows
      : sources.machineRows
  const boardRows = oldBoard && oldBoard.sessionRows === sessionRows && oldBoard.projectRows === projectRows &&
    oldBoard.worktreeRows === worktreeRows && oldBoard.machineRows === machineRows
    ? oldBoard
    : { sessionRows, projectRows, worktreeRows, machineRows }
  const hasSessionRows = sessionRows.length > 0
  const { zeroSessionRowsResult } = sources
  const previousRuntime = previous?.runtimeRows
  const runtimeRows = previousRuntime &&
    previousRuntime.machineRows === sources.machineRows &&
    previousRuntime.zeroSessionRowsResult === zeroSessionRowsResult &&
    previousRuntime.hasSessionRows === hasSessionRows &&
    previousRuntime.fleetComplete === fleetComplete
    ? previousRuntime
    : { machineRows: sources.machineRows, zeroSessionRowsResult, hasSessionRows, fleetComplete }
  return { sessions, mentionRows: mentionRows ?? [], overviewRows, boardRows, machineRows: sources.machineRows, runtimeRows }
}

function TeamMachineRosterProvider({ children }: { children: ReactNode }) {
  const fixtureRows = useFixtureRows()
  const source = useZeroSessionSource()
  const { summary } = useZeroSessionRuntime()
  const zeroMachines = useZeroMachines()
  const sources = useTeamMachineOverviewRowSources(fixtureRows, summary, zeroMachines)
  const fleetComplete = zeroMachines.result?.type === 'complete' && cloudFleetMachineCoverage(
    activeCloudFleetMachineIDs(),
    zeroMachines.rows.map((machine) => machine.machine_id),
  )
  const pending = usePendingSessionLaunches()
  const [store] = useState(() => new TeamMachineRosterStore(rosterSlices(sources, source.read(), fixtureRows, pending, fleetComplete)))
  useLayoutEffect(() => {
    const publish = () => {
      const collection = source.read()
      store.write(rosterSlices(sources, collection, fixtureRows, pending, fleetComplete, store.values))
      store.notify()
      if (pending.length) acknowledgePendingSessions(collection.rows)
    }
    const unsubscribe = source.listen(publish)
    publish()
    return unsubscribe
  }, [fixtureRows, fleetComplete, pending, source, sources, store])
  return <TeamMachineRosterContext.Provider value={store}>{children}</TeamMachineRosterContext.Provider>
}

function useRosterStore() {
  const store = useContext(TeamMachineRosterContext)
  if (!store) throw new Error('Roster readers must be used within an <TeamMachineProvider>')
  return store
}

function useRosterSlice<K extends keyof TeamMachineRosterSlices>(key: K, enabled = true) {
  const store = useRosterStore()
  const [subscribe, read] = useMemo(() => [
    (listener: () => void) => enabled ? store.subscribe(key, listener) : unsubscribeNothing,
    () => store.values[key],
  ] as const, [enabled, key, store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineSessionsSelector<T>(
  select: (sessions: TeamMachineSessions) => T,
  equal: (a: T, b: T) => boolean = Object.is,
  enabled = true,
): T {
  const store = useRosterStore()
  const cacheRef = useRef<{
    store: TeamMachineRosterStore
    select: (sessions: TeamMachineSessions) => T
    equal: (a: T, b: T) => boolean
    input: TeamMachineSessions
    value: T
  } | null>(null)
  const [subscribe, read] = useMemo(() => {
    const read = () => {
      let cache = cacheRef.current
      if (!cache || cache.store !== store || cache.select !== select || cache.equal !== equal) {
        const input = store.values.sessions
        cache = { store, select, equal, input, value: select(input) }
        cacheRef.current = cache
        return cache.value
      }
      if (!enabled) return cache.value
      const next = store.values.sessions
      if (next !== cache.input) {
        cache.input = next
        const selected = select(next)
        if (!equal(cache.value, selected)) cache.value = selected
      }
      return cache.value
    }
    return [
      (listener: () => void) => (enabled ? store.subscribe('sessions', listener) : unsubscribeNothing),
      read,
    ] as const
  }, [enabled, equal, select, store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineSessionsReader() {
  return useRosterStore().readSessions
}

const readNoMentionRows = () => null

export function useOptionalSessionMentionRowsReader(): () => readonly SessionMentionRow[] | null {
  const store = useContext(TeamMachineRosterContext)
  return store ? store.readMentionRows : readNoMentionRows
}

const readUndefinedSession = (): SessionRow | undefined => undefined
const subscribeNothing = () => unsubscribeNothing

export function useTeamMachineRosterSession(
  id: string | undefined,
  gate?: LiveSubscriptionGate,
) {
  const store = useContext(TeamMachineRosterContext)
  const [subscribe, read] = useMemo(() => {
    if (!id || !store) {
      return [subscribeNothing, readUndefinedSession] as const
    }
    if (!gate) {
      return [
        (listener: () => void) => store.subscribe('sessions', listener),
        () => store.readSession(id),
      ] as const
    }
    let initialized = false
    let cached: SessionRow | undefined
    const readSession = () => {
      if (gate.active) {
        initialized = true
        cached = store.readSession(id)
        return cached
      }
      return initialized ? cached : undefined
    }
    const subscribeGated = (listener: () => void) => {
      const onSource = () => {
        if (gate.active) listener()
      }
      const unsubStore = store.subscribe('sessions', onSource)
      const unsubGate = gate.subscribe(listener)
      return () => {
        unsubStore()
        unsubGate()
      }
    }
    return [subscribeGated, readSession] as const
  }, [gate, id, store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineBoardRowReader() {
  return useRosterStore().readBoardRows
}

export function useTeamMachineSpeech(): TeamMachineSpeech {
  return useTeamMachineSlice('speech', 'useTeamMachineSpeech')
}

export function useTeamMachineSpeechConfig(): TeamMachineSpeechConfig {
  return useTeamMachineSlice('speechConfig', 'useTeamMachineSpeechConfig')
}

export function useTeamMachineConnection(): TeamMachineConnectionState {
  return useTeamMachineSlice('connectionState', 'useTeamMachineConnection')
}

const selectDaemonVersion = (model: TeamMachineViewModel) => model.version

export function useTeamMachineDaemonVersion() {
  return useModelStoreSelector(
    selectDaemonVersion,
    'useTeamMachineDaemonVersion must be used within an <TeamMachineProvider>',
  )
}

export function useTeamMachineConnectionValue(): TeamMachineConnection {
  return useTeamMachineSlice('connection', 'useTeamMachineConnectionValue')
}

export function useTeamMachineConnected(): boolean {
  const { status } = useTeamMachineConnectionValue()
  const sync = useZeroConnectionState()
  const conformance = useConformanceScenario()
  return status === 'fixture' ||
    (status === 'live' && (sync.name === 'connected' || FIXTURE_ONLY || !!conformance))
}

export function useOptionalTeamMachineConnectionValue(): TeamMachineConnection | null {
  return useSlice(TeamMachineStoreContext, 'connection', null)
}

export function useTeamMachineSessionsRead(): TeamMachineSessionsRead {
  return useTeamMachineSlice('sessionsRead', 'useTeamMachineSessionsRead')
}

export function useTeamMachineDefaultChat(): DefaultChatTarget {
  return useTeamMachineSlice('defaultChat', 'useTeamMachineDefaultChat')
}

export function useTeamMachineSessions(enabled = true): TeamMachineSessions {
  return useRosterSlice('sessions', enabled)
}

type BoardRoster = Pick<TeamMachineRosterSlices, 'sessions' | 'boardRows'>

export function useTeamMachineBoardState(
  enabled: boolean,
  sameStructure: (previous: BoardRoster, next: BoardRoster) => boolean,
  orderResetKey: string,
) {
  const missing = 'useTeamMachineBoardState must be used within an <TeamMachineProvider>'
  const sessionsRead = useSliceWhen(TeamMachineStoreContext, 'sessionsRead', enabled, missing)
  const defaultChat = useSliceWhen(TeamMachineStoreContext, 'defaultChat', enabled, missing)
  const store = useRosterStore()
  const readRoster = useMemo(() => {
    let input: TeamMachineRosterSlices | undefined
    let snapshot: BoardRoster | undefined
    return (): BoardRoster => {
      const next = store.values
      if (input !== next) {
        if (!input || !sameStructure(input, next)) snapshot = next
        input = next
      }
      return snapshot!
    }
  }, [orderResetKey, sameStructure, store])
  const [subscribe, read] = useMemo(() => {
    if (!enabled) return [subscribeNothing, (): null => null] as const
    const subscribe = (listener: () => void) => {
      const stopSessions = store.subscribe('sessions', listener)
      const stopRows = store.subscribe('boardRows', listener)
      return () => { stopSessions(); stopRows() }
    }
    return [subscribe, readRoster] as const
  }, [enabled, readRoster, store])
  const roster = useSyncExternalStore<BoardRoster | null>(subscribe, read, read)
  return useMemo(() =>
    sessionsRead && defaultChat && roster
      ? { sessionsRead, defaultChat, sessions: roster.sessions, overviewRows: roster.boardRows }
      : null,
    [defaultChat, roster, sessionsRead],
  )
}

export function useTeamMachineMachineRows(enabled: boolean): TeamMachineOverviewRows['machineRows'] | null
export function useTeamMachineMachineRows(): TeamMachineOverviewRows['machineRows']
export function useTeamMachineMachineRows(enabled = true) {
  return useTeamMachineMachineRowsSelector(enabled ? selectMachineRows : skipMachineRows, Object.is, enabled)
}

export function useTeamMachineOverviewRowData(): TeamMachineOverviewRows {
  return useRosterSlice('overviewRows')
}

export function useTeamMachineOnboardingSyncLoaded(): boolean {
  const store = useRosterStore()
  const [subscribe, read] = useMemo(() => [
    (listener: () => void) => {
      const stopRuntime = store.subscribe('runtimeRows', listener)
      const stopOverview = store.subscribe('overviewRows', listener)
      return () => { stopRuntime(); stopOverview() }
    },
    () => store.values.runtimeRows.fleetComplete &&
      store.values.overviewRows.zeroSessionRowsResult?.type === 'complete' &&
      store.values.overviewRows.zeroProjectsResult?.type === 'complete',
  ] as const, [store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineBoardRowData(enabled = true): TeamMachineBoardRows {
  return useRosterSlice('boardRows', enabled)
}

export function useTeamMachineBoardMetaRows(
  enabled = true,
): Pick<TeamMachineBoardRows, 'projectRows' | 'worktreeRows' | 'machineRows'> {
  const store = useRosterStore()
  const cacheRef = useRef<{
    store: TeamMachineRosterStore
    input: TeamMachineBoardRows
    value: Pick<TeamMachineBoardRows, 'projectRows' | 'worktreeRows' | 'machineRows'>
  } | null>(null)
  const [subscribe, read] = useMemo(() => {
    const read = () => {
      let cache = cacheRef.current
      if (!cache || cache.store !== store) {
        const input = store.values.boardRows
        cache = {
          store,
          input,
          value: {
            projectRows: input.projectRows,
            worktreeRows: input.worktreeRows,
            machineRows: input.machineRows,
          },
        }
        cacheRef.current = cache
        return cache.value
      }
      if (!enabled) return cache.value
      const next = store.values.boardRows
      if (next !== cache.input) {
        cache.input = next
        if (
          next.projectRows !== cache.value.projectRows ||
          next.worktreeRows !== cache.value.worktreeRows ||
          next.machineRows !== cache.value.machineRows
        ) {
          cache.value = {
            projectRows: next.projectRows,
            worktreeRows: next.worktreeRows,
            machineRows: next.machineRows,
          }
        }
      }
      return cache.value
    }
    return [
      (listener: () => void) => (enabled ? store.subscribe('boardRows', listener) : unsubscribeNothing),
      read,
    ] as const
  }, [enabled, store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineProjectWorktreeRows(): Pick<TeamMachineBoardRows, 'projectRows' | 'worktreeRows'> {
  const store = useRosterStore()
  const [subscribe, read] = useMemo(() => {
    let input = store.values.boardRows
    let value: Pick<TeamMachineBoardRows, 'projectRows' | 'worktreeRows'> = {
      projectRows: input.projectRows,
      worktreeRows: input.worktreeRows,
    }
    const read = () => {
      const next = store.values.boardRows
      if (next !== input) {
        input = next
        if (next.projectRows !== value.projectRows || next.worktreeRows !== value.worktreeRows) {
          value = { projectRows: next.projectRows, worktreeRows: next.worktreeRows }
        }
      }
      return value
    }
    return [(listener: () => void) => store.subscribe('boardRows', listener), read] as const
  }, [store])
  return useSyncExternalStore(subscribe, read, read)
}

const readUndefinedString = (): string | undefined => undefined

export function useTeamMachineMachineLabel(machineId: string | undefined): string | undefined {
  const store = useRosterStore()
  const [subscribe, read] = useMemo(() => {
    if (!machineId) return [subscribeNothing, readUndefinedString] as const
    const read = () => {
      const row = store.values.machineRows.find((machine) => machine.machine_id === machineId)
      return row?.label ?? undefined
    }
    return [(listener: () => void) => store.subscribe('machineRows', listener), read] as const
  }, [machineId, store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineWorktreeBranch(worktreeId: string | undefined): string | undefined {
  const store = useRosterStore()
  const [subscribe, read] = useMemo(() => {
    if (!worktreeId) return [subscribeNothing, readUndefinedString] as const
    const read = () => {
      const row = store.values.boardRows.worktreeRows.find((worktree) => worktree.worktree_id === worktreeId)
      return row?.branch ?? undefined
    }
    return [(listener: () => void) => store.subscribe('boardRows', listener), read] as const
  }, [store, worktreeId])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineProjectName(projectId: string | undefined): string | undefined {
  const store = useRosterStore()
  const [subscribe, read] = useMemo(() => {
    if (!projectId) return [subscribeNothing, readUndefinedString] as const
    const read = () => {
      const row = store.values.boardRows.projectRows.find((project) => project.project_id === projectId)
      return row?.name ?? undefined
    }
    return [(listener: () => void) => store.subscribe('boardRows', listener), read] as const
  }, [projectId, store])
  return useSyncExternalStore(subscribe, read, read)
}

const selectMachineRows = (rows: TeamMachineOverviewRows['machineRows']) => rows
const skipMachineRows = () => null

export function useTeamMachineMachineRowsSelector<R>(
  selector: (rows: TeamMachineOverviewRows['machineRows']) => R,
  isEqual: (prev: R, next: R) => boolean = Object.is,
  enabled = true,
): R {
  const store = useRosterStore()
  const cacheRef = useRef<{
    store: TeamMachineRosterStore
    selector: (rows: TeamMachineOverviewRows['machineRows']) => R
    isEqual: (prev: R, next: R) => boolean
    rows: TeamMachineOverviewRows['machineRows']
    value: R
  } | null>(null)
  const [subscribe, read] = useMemo(() => {
    const read = () => {
      let cache = cacheRef.current
      if (!cache || cache.store !== store || cache.selector !== selector || cache.isEqual !== isEqual) {
        const rows = store.values.machineRows
        cache = { store, selector, isEqual, rows, value: selector(rows) }
        cacheRef.current = cache
        return cache.value
      }
      if (!enabled) return cache.value
      const next = store.values.machineRows
      if (next !== cache.rows) {
        cache.rows = next
        const selected = selector(next)
        if (!isEqual(cache.value, selected)) cache.value = selected
      }
      return cache.value
    }
    return [
      (listener: () => void) => (enabled ? store.subscribe('machineRows', listener) : unsubscribeNothing),
      read,
    ] as const
  }, [enabled, isEqual, selector, store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useSessionMentionRows(enabled = true) {
  const store = useContext(TeamMachineRosterContext)
  const [subscribe, read] = useMemo(() => [
    (listener: () => void) => enabled && store ? store.subscribe('mentionRows', listener) : unsubscribeNothing,
    () => enabled && store ? store.values.mentionRows : null,
  ] as const, [enabled, store])
  return useSyncExternalStore(subscribe, read, read)
}

export function useTeamMachineTreeChanges(): TeamMachineTreeChanges {
  return useTeamMachineChangesSlice('treeChanges', 'useTeamMachineTreeChanges')
}

export function useTeamMachineConversationLoadState(): TeamMachineConversationLoadState {
  return useTeamMachineChangesSlice('conversationLoadState', 'useTeamMachineConversationLoadState')
}

export function useTeamMachineConversationLoadedReader(): (sessionId: string) => boolean {
  const store = useContext(TeamMachineChangesContext.store)
  if (!store) throw new Error('useTeamMachineConversationLoadedReader must be used within an <TeamMachineProvider>')
  return useCallback(
    (sessionId: string) => Boolean(store.values.conversationLoadState.zeroConversationLoadedBySession[sessionId]),
    [store],
  )
}

export function useTeamMachineSessionGitChanges(): TeamMachineSessionGitChanges {
  return useTeamMachineChangesSlice('sessionGitChanges', 'useTeamMachineSessionGitChanges')
}

export function useTeamMachineSessionDiffFileCount(sessionId: string | undefined): number {
  const selector = useCallback(
    (changes: TeamMachineSessionGitChanges) =>
      sessionId
        ? (changes.sessionGitActivityBySession[sessionId]?.activity?.file_count ??
          changes.changedFilesBySession[sessionId]?.length ??
          0)
        : 0,
    [sessionId],
  )
  return useSliceSelector(
    TeamMachineChangesContext,
    'sessionGitChanges',
    selector,
    'useTeamMachineSessionDiffFileCount must be used within an <TeamMachineProvider>',
  )
}

export function useTeamMachineSessionGitActivity(
  sessionId: string | undefined,
): TeamMachineSessionGitChanges['sessionGitActivityBySession'][string] | undefined {
  const selector = useCallback(
    (changes: TeamMachineSessionGitChanges) =>
      sessionId ? changes.sessionGitActivityBySession[sessionId] : undefined,
    [sessionId],
  )
  return useSliceSelector(
    TeamMachineChangesContext,
    'sessionGitChanges',
    selector,
    'useTeamMachineSessionGitActivity must be used within an <TeamMachineProvider>',
  )
}

export function useTeamMachineSessionCommitCount(sessionId: string | undefined): number {
  const selector = useCallback(
    (changes: TeamMachineSessionGitChanges) => {
      const commits = sessionId ? changes.sessionGitActivityBySession[sessionId]?.activity?.commits : undefined
      if (!commits?.length) return 0
      let count = 0
      for (const commit of commits) {
        if (commit.links.some((link) => link.session_id === sessionId)) count += 1
      }
      return count
    },
    [sessionId],
  )
  return useSliceSelector(
    TeamMachineChangesContext,
    'sessionGitChanges',
    selector,
    'useTeamMachineSessionCommitCount must be used within an <TeamMachineProvider>',
  )
}

export function useTeamMachineCommands(): TeamMachineCommands {
  return useTeamMachineSlice('commands', 'useTeamMachineCommands')
}

export function useTeamMachineConversation(): TeamMachineConversation {
  return useSlice(
    TeamMachineConversationContext,
    'conversation',
    'useTeamMachineConversation must be used within an <TeamMachineProvider>',
  )
}

const missingModelValue = Symbol()

function useConcurrentModelStoreSelector<R>(
  modelStore: TeamMachineModelStore,
  select: (model: TeamMachineViewModel) => R,
  isEqual: (prev: R, next: R) => boolean = Object.is,
): R {
  const liveModel = modelStore.current
  const committedRef = useRef<{
    store: TeamMachineModelStore
    select: (model: TeamMachineViewModel) => R
    isEqual: (prev: R, next: R) => boolean
    model: TeamMachineViewModel
    value: R
  } | null>(null)
  const [pending, setPending] = useState<{
    store: TeamMachineModelStore
    select: (model: TeamMachineViewModel) => R
    isEqual: (prev: R, next: R) => boolean
    model: TeamMachineViewModel
    value: R
  } | null>(null)

  const committed = committedRef.current
  const pendingMatches =
    pending !== null &&
    pending.store === modelStore &&
    pending.select === select &&
    pending.isEqual === isEqual &&
    pending.model === liveModel
  const committedMatches =
    committed !== null &&
    committed.store === modelStore &&
    committed.select === select &&
    committed.isEqual === isEqual &&
    committed.model === liveModel

  const current = pendingMatches
    ? pending.value
    : committedMatches
      ? committed.value
      : select(liveModel)

  useLayoutEffect(() => {
    committedRef.current = { store: modelStore, select, isEqual, model: liveModel, value: current }
  }, [modelStore, select, isEqual, liveModel, current])

  useLayoutEffect(() => {
    const check = (transition: boolean) => {
      const nextModel = modelStore.current
      const last = committedRef.current
      if (last && last.model === nextModel) return
      const next = select(nextModel)
      if (last && isEqual(last.value, next)) {
        committedRef.current = { ...last, model: nextModel }
        return
      }
      const nextPending = { store: modelStore, select, isEqual, model: nextModel, value: next }
      if (transition) {
        startTransition(() => {
          setPending(nextPending)
        })
      } else {
        setPending(nextPending)
      }
    }
    check(false)
    return modelStore.subscribe(() => check(true))
  }, [modelStore, select, isEqual])

  return current
}

function useSynchronousModelStoreSelector<R>(
  modelStore: TeamMachineModelStore,
  select: (model: TeamMachineViewModel) => R,
  isEqual: (prev: R, next: R) => boolean = Object.is,
): R {
  const [subscribe, read] = useMemo(() => {
    let input: TeamMachineViewModel | typeof missingModelValue = missingModelValue
    let value: R | typeof missingModelValue = missingModelValue
    const read = () => {
      const nextModel = modelStore.current
      if (nextModel !== input) {
        input = nextModel
        const selected = select(nextModel)
        if (value === missingModelValue || !isEqual(value, selected)) value = selected
      }
      return value as R
    }
    return [modelStore.subscribe, read] as const
  }, [isEqual, modelStore, select])
  return useSyncExternalStore(subscribe, read, read)
}

const useModelStoreSelectorImpl = concurrentStoreUpdates
  ? useConcurrentModelStoreSelector
  : useSynchronousModelStoreSelector

function useModelStoreSelector<R>(
  select: (model: TeamMachineViewModel) => R,
  missingProviderError: string,
  isEqual: (prev: R, next: R) => boolean = Object.is,
): R {
  const modelStore = useContext(TeamMachineModelStoreContext)
  if (!modelStore) throw new Error(missingProviderError)
  return useModelStoreSelectorImpl(modelStore, select, isEqual)
}

export function useSessionActivity(sessionId: string): TeamMachineDetail['activityBySession'][string] | undefined {
  const select = useCallback((model: TeamMachineViewModel) => model.activityBySession[sessionId], [sessionId])
  return useModelStoreSelector(select, 'useSessionActivity must be used within an <TeamMachineProvider>')
}

type SessionStream = TeamMachineDetail['streamingBySession'][string] | undefined

const readSessionStream = (stream: SessionStream) => stream

export function useSessionStreaming<T>(sessionId: string, project: (stream: SessionStream) => T): T
export function useSessionStreaming(sessionId: string): SessionStream
export function useSessionStreaming(sessionId: string, project: (stream: SessionStream) => unknown = readSessionStream) {
  const select = useCallback((model: TeamMachineViewModel) => project(model.streamingBySession[sessionId]), [sessionId, project])
  return useModelStoreSelector(select, 'useSessionStreaming must be used within an <TeamMachineProvider>')
}

export function useSessionStopsActivity(sessionId: string, seq: number | undefined, tsMs: number | undefined) {
  const select = useCallback((model: TeamMachineViewModel) => {
    if (tsMs == null) return false
    if (seq != null && (model.turnEndBySession[sessionId]?.seq ?? 0) > seq) return true
    const stream = model.streamingBySession[sessionId]
    return !!stream?.text.trim() && (stream.turnId != null || stream.tsMs >= tsMs)
  }, [sessionId, seq, tsMs])
  return useModelStoreSelector(select, 'useSessionStopsActivity must be used within an <TeamMachineProvider>')
}

export function useSessionConversationLoaded(sessionId: string): boolean {
  const select = useCallback(
    (loadState: TeamMachineConversationLoadState) => loadState.zeroConversationLoadedBySession?.[sessionId] ?? false,
    [sessionId],
  )
  return useSliceSelector(
    TeamMachineChangesContext,
    'conversationLoadState',
    select,
    'useSessionConversationLoaded must be used within an <TeamMachineProvider>',
  )
}

import { useEffect, useMemo, useRef, type RefObject } from 'react'
import { markChatMilestone } from './perfProbe'
import { getZeroDiagnostics, recordDiagnosticEvent, secretPresence } from './diagnostics'
import type { TeamMachineConnection } from './types'
import type { TeamMachineOverviewRows } from './store'
import { requestZeroClientReMint, useZeroConnectionState } from './zeroClient'

export type QueryResultLike = { type?: string } | undefined
const ZERO_MATERIALIZATION_STALL_MS = 25_000

function queryResultRecord(result: QueryResultLike): Record<string, unknown> | undefined {
  // Zero query result details are plain objects; keep the assertion at the diagnostic boundary.
  return result && typeof result === 'object' ? (result as Record<string, unknown>) : undefined
}

function errorDiagnostic(error: unknown) {
  if (!error || typeof error !== 'object') return undefined
  const record = error as Record<string, unknown>
  return {
    type: typeof record.type === 'string' ? record.type : undefined,
    message: typeof record.message === 'string' ? record.message : undefined,
    details: typeof record.details === 'string' ? record.details.slice(0, 300) : undefined,
  }
}

export function queryResultDiagnostic(result: QueryResultLike) {
  const record = queryResultRecord(result)
  return {
    type: typeof record?.type === 'string' ? record.type : 'none',
    keys: record ? Object.keys(record).sort() : [],
    error: errorDiagnostic(record?.error),
  }
}

export type SelectedMessageDiagnosticSnapshot = {
  result: QueryResultLike
  rowsLength: number
}

export function useSelectedMessageQueryDiagnostics({
  zeroSessionRowsResult,
  zeroSelectedMessageResult,
  selectedSessionId,
  hasSessionRows,
  readSessionRowsLength,
  selectedMessageRowsLength,
}: {
  zeroSessionRowsResult: QueryResultLike
  zeroSelectedMessageResult: QueryResultLike
  selectedSessionId?: string
  hasSessionRows: boolean
  readSessionRowsLength: () => number
  selectedMessageRowsLength: number
}) {
  const lastZeroQueryDiagnosticRef = useRef('')
  useEffect(() => {
    const overview = queryResultDiagnostic(zeroSessionRowsResult)
    const selected = selectedSessionId
      ? queryResultDiagnostic(zeroSelectedMessageResult)
      : { type: 'disabled', keys: [], error: undefined }
    // deduplicate on query state and empty/non-empty transitions rather than
    // raw row counts so every arriving message does not serialize and append a
    // device-log journal line during live chat scroll.
    const key = JSON.stringify({
      overview,
      selectedSessionId,
      selected,
      hasSessionRows,
      hasSelectedMessages: selectedMessageRowsLength > 0,
    })
    if (lastZeroQueryDiagnosticRef.current === key) return
    lastZeroQueryDiagnosticRef.current = key
    if (selectedSessionId) {
      markChatMilestone(selectedSessionId, 'selected')
      if (selected.type === 'complete') markChatMilestone(selectedSessionId, 'complete')
    }
    recordDiagnosticEvent('zero.query', {
      overview: overview.type,
      overviewKeys: overview.keys,
      overviewError: overview.error,
      selected: selected.type,
      selectedKeys: selected.keys,
      selectedError: selected.error,
      selectedSessionId,
      sessionRows: readSessionRowsLength(),
      selectedMessages: selectedMessageRowsLength,
    })
  }, [
    selectedMessageRowsLength,
    selectedSessionId,
    hasSessionRows,
    readSessionRowsLength,
    zeroSelectedMessageResult,
    zeroSessionRowsResult,
  ])
}

export function useTeamMachineDiagnostics({
  fixtureOnly,
  fixtureAllowed,
  configReady,
  initialLoadDeferred,
  disconnected,
  connection,
  zeroSessionRowsResult,
  selectedMessageDiagRef,
  selectedSessionId,
  overviewRowsSource,
  hasSessionRows,
  readOverviewRows,
}: {
  fixtureOnly: boolean
  fixtureAllowed: boolean
  configReady: boolean
  initialLoadDeferred: boolean
  disconnected: boolean
  connection: TeamMachineConnection
  zeroSessionRowsResult: QueryResultLike
  selectedMessageDiagRef: RefObject<SelectedMessageDiagnosticSnapshot>
  selectedSessionId?: string
  overviewRowsSource: string
  hasSessionRows: boolean
  readOverviewRows: () => TeamMachineOverviewRows
}) {
  const zeroConnection = useZeroConnectionState().name
  const lastConnectionDiagnosticRef = useRef('')
  const materializationStallRef = useRef<{
    key: string
    startedAtMs: number
    reMintRequested: boolean
  } | null>(null)

  useEffect(() => {
    const key = JSON.stringify({
      status: connection.status,
      url: connection.url,
      token: !!connection.token,
      pin: !!connection.pin,
      error: connection.error ?? '',
    })
    if (lastConnectionDiagnosticRef.current === key) return
    lastConnectionDiagnosticRef.current = key
    recordDiagnosticEvent('connection.state', {
      status: connection.status,
      url: connection.url,
      token: secretPresence(connection.token),
      pin: secretPresence(connection.pin),
      error: connection.error,
    })
  }, [connection])

  useEffect(() => {
    const overview = queryResultDiagnostic(zeroSessionRowsResult)
    if (
      disconnected ||
      initialLoadDeferred ||
      connection.status !== 'live' ||
      zeroConnection !== 'connected' ||
      overviewRowsSource !== 'zero' ||
      overview.type !== 'unknown' ||
      hasSessionRows
    ) {
      materializationStallRef.current = null
      return
    }

    const key = JSON.stringify({
      url: connection.url,
      overview: overview.type,
    })

    const now = Date.now()
    if (materializationStallRef.current?.key !== key) {
      materializationStallRef.current = {
        key,
        startedAtMs: now,
        reMintRequested: false,
      }
    }

    const remainingMs = Math.max(
      0,
      ZERO_MATERIALIZATION_STALL_MS -
        (now - materializationStallRef.current.startedAtMs)
    )
    const timer = setTimeout(() => {
      const state = materializationStallRef.current
      if (!state || state.key !== key || state.reMintRequested) return
      // no client was minted (schema gate blocked / no server URL): rows are
      // legitimately absent and a re-mint cannot help — it just drops local
      // state in a loop (and its zero.delete error spammed dev LogBox).
      if (getZeroDiagnostics()?.disabled) return
      state.reMintRequested = true
      const elapsedMs = Date.now() - state.startedAtMs
      void requestZeroClientReMint('zero-materialization-stall').then((reMintRequested) =>
        recordDiagnosticEvent('zero.materialization_stall', {
          elapsedMs,
          overview: overview.type,
          reMintRequested,
        })
      )
    }, remainingMs)

    return () => clearTimeout(timer)
  }, [
    connection.status,
    connection.url,
    disconnected,
    initialLoadDeferred,
    overviewRowsSource,
    hasSessionRows,
    zeroConnection,
    zeroSessionRowsResult,
  ])

  return useMemo(
    () => ({
      fixtureOnly,
      fixtureAllowed,
      configReady,
      initialLoadDeferred,
      disconnected,
      zero: {
        overviewResult: queryResultDiagnostic(zeroSessionRowsResult),
        get selectedMessageResult() {
          return selectedSessionId
            ? queryResultDiagnostic(selectedMessageDiagRef.current.result)
            : { type: 'disabled', keys: [], error: undefined }
        },
        selectedSessionId,
        get selectedMessageRows() {
          return selectedMessageDiagRef.current.rowsLength
        },
        source: overviewRowsSource,
        get zeroSessionRows() { return readOverviewRows().zeroSessionRowsCount },
      },
      get counts() {
        const rows = readOverviewRows()
        return {
          sessions: rows.sessionRows.length,
          projects: rows.projectRows.length,
          machines: rows.machineRows.length,
          worktrees: rows.worktreeRows.length,
          localServers: rows.localServerRows.length,
        }
      },
    }),
    [
      configReady,
      disconnected,
      fixtureAllowed,
      fixtureOnly,
      initialLoadDeferred,
      overviewRowsSource,
      readOverviewRows,
      selectedMessageDiagRef,
      selectedSessionId,
      zeroSessionRowsResult,
    ]
  )
}

import { useEffect, useState } from 'react'
import { TeamMachineClient } from '~/features/tm/api'
import type { FeedEventDetail } from './feedEventDetail'

export type ToolOutputView = { text: string; running: boolean }

// the row was tapped mid-run, so its own status goes stale once the call ends.
export function toolStatus(detail: FeedEventDetail, output: ToolOutputView | undefined): string | undefined {
  return detail.status === 'running' && output && !output.running ? 'done' : detail.status
}

// what the opened call printed. a running call's read is held by the daemon
// until it prints more, so an open sheet follows it without a timer.
export function useToolOutput(detail: FeedEventDetail | null): ToolOutputView | undefined {
  const [shown, setShown] = useState<{ detail: FeedEventDetail; view: ToolOutputView }>()
  useEffect(() => {
    if (!detail?.sessionId || !detail.callId) return
    const { sessionId, callId } = detail
    const open = new AbortController()
    const client = new TeamMachineClient()
    async function follow() {
      let running = detail!.status === 'running'
      let seen = running ? 'none' : undefined
      do {
        const read = await client.toolOutput(sessionId, callId, seen, open.signal)
        if (open.signal.aborted) return
        if (!read) continue
        running = read.output.running
        seen = read.version
        setShown({ detail: detail!, view: { text: read.output.text, running } })
      } while (running)
    }
    follow().catch(() => {
      if (!open.signal.aborted) setShown({ detail, view: { text: 'The output could not be read.', running: false } })
    })
    return () => open.abort()
  }, [detail])
  return shown && shown.detail === detail ? shown.view : undefined
}

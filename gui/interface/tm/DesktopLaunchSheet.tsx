import { Suspense, lazy, useCallback, useEffect, useState, useSyncExternalStore } from 'react'
import type { LaunchSheetRequest } from '~/screens/launch/LaunchSheetHost'

const LazyLaunchSheetHost = lazy(() =>
  import('./DesktopLaunchSheetHost').then((module) => ({ default: module.DesktopLaunchSheetHost })),
)

// the window's launch sheet, which a chat's menu opens for a handoff or a child session
let openLaunchSheet: ((request: LaunchSheetRequest) => void) | undefined
const launchSheetListeners = new Set<() => void>()

function setLaunchSheetOpener(next: typeof openLaunchSheet) {
  openLaunchSheet = next
  for (const listener of launchSheetListeners) listener()
}

function subscribeLaunchSheet(listener: () => void) {
  launchSheetListeners.add(listener)
  return () => launchSheetListeners.delete(listener)
}

export function useLaunchSheet() {
  return useSyncExternalStore(subscribeLaunchSheet, () => openLaunchSheet, () => undefined)
}

export function DesktopLaunchSheet({ onOpen }: { onOpen: (sessionId: string) => void }) {
  const [open, setOpen] = useState(false)
  const [openSeq, setOpenSeq] = useState(0)
  const [request, setRequest] = useState<LaunchSheetRequest>()
  const openRequest = useCallback((next: LaunchSheetRequest) => {
    setRequest(next)
    setOpenSeq((seq) => seq + 1)
    setOpen(true)
  }, [])
  useEffect(() => {
    setLaunchSheetOpener(openRequest)
    return () => {
      if (openLaunchSheet === openRequest) setLaunchSheetOpener(undefined)
    }
  }, [openRequest])
  if (!request) return null
  return (
    <Suspense fallback={null}>
      <LazyLaunchSheetHost open={open} openSeq={openSeq} request={request} onOpen={onOpen} onOpenChange={setOpen} />
    </Suspense>
  )
}

import { startTransition, useEffect, useMemo, useState } from 'react'
import type { DiffLine } from '~/features/tm/types'
import { filePatchInBackground, sharedPatchInBackground } from './prepareDisplayPatchWorker.ios'

type Settled<T> =
  | { request: () => Promise<T>; ok: true; value: T }
  | { request: () => Promise<T>; ok: false; cause: unknown }

// a worker result belongs to the request that produced it; until the current request settles there is none
function usePreparedPatch<T>(request: (() => Promise<T>) | null) {
  const [settled, setSettled] = useState<Settled<T>>()
  useEffect(() => {
    if (!request) return
    let active = true
    request().then(
      (value) => { if (active) startTransition(() => setSettled({ request, ok: true, value })) },
      (cause) => { if (active) setSettled({ request, ok: false, cause }) },
    )
    return () => { active = false }
  }, [request])
  if (!request) return null
  if (settled?.request !== request) return undefined
  if (!settled.ok) throw settled.cause
  return settled.value
}

export function useDisplayFilePatch(lines: readonly DiffLine[], patch: string | undefined) {
  const request = useMemo(() => () => filePatchInBackground(lines, patch), [lines, patch])
  return usePreparedPatch(request)
}

export function useDisplaySharedPatch(content: string | undefined) {
  const request = useMemo(() => content ? () => sharedPatchInBackground(content) : null, [content])
  return usePreparedPatch(request)
}

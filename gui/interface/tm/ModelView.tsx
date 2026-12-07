import { lazy, Suspense, useEffect, useState } from 'react'
import { style } from 'one'
import { IS_WEB } from '~/features/tm/platform'
import { column, fill } from '~/interface/layout'

const stage = style(column, fill, { minHeight: 0 })

type BrowserGpu = { requestAdapter(): Promise<unknown> }
let adapterReady: Promise<boolean> | undefined

function probeWebGPU() {
  const gpu = globalThis.navigator && 'gpu' in navigator ? navigator.gpu as BrowserGpu | undefined : undefined
  return gpu
    ? (adapterReady ??= gpu.requestAdapter().then(Boolean, () => false))
    : Promise.resolve(false)
}

export function useModelPreview(enabled: boolean) {
  const [available, setAvailable] = useState(!IS_WEB)
  useEffect(() => {
    if (!IS_WEB || !enabled) return
    let active = true
    void probeWebGPU().then((ready) => {
      if (active) setAvailable(ready)
    })
    return () => { active = false }
  }, [enabled])
  return enabled && available
}

// one/game and typegpu load with the first model shown, not with the app
const ModelScene = lazy(() => import('./ModelScene').then((m) => ({ default: m.ModelScene })))

// a shared glTF binary as a model you can orbit with drag and pinch
export function ModelView({ url }: { url: string }) {
  return (
    <div {...stage}>
      <Suspense>
        <ModelScene url={url} />
      </Suspense>
    </div>
  )
}

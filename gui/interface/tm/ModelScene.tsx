import { useEffect, useState } from 'react'
import { Scene, type ModelViewerPart } from 'one/game'

export function ModelScene({ url }: { url: string }) {
  const [parts, setParts] = useState<readonly ModelViewerPart[]>()
  useEffect(() => {
    let active = true
    void fetch(url)
      .then((response) => response.arrayBuffer())
      .then((data) => {
        if (active) setParts(Scene.glb(data))
      })
    return () => {
      active = false
    }
  }, [url])
  return parts ? <Scene.ModelViewer parts={parts} style={{ flex: 1, minHeight: 0 }} /> : null
}

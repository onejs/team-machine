import { type ShaderProps } from 'one'
import * as UI from 'one/ui'
import { Values } from 'one/values'
import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { schemeWipeBackdropSource } from './schemeWipeShader'
import { wipeFront, WIPE_MS, type Scheme } from './schemeWipeTiming'

type Front = readonly [number, number, number, number]

// the window keeps showing its frame from before the change, titlebar included, and a
// backdrop shader mounted for the change samples that frame and draws over the window
export function useSchemeWipe(scheme: Scheme): [Scheme, ReactNode] {
  const [front] = useState(() => Values.value<Front>([0, -1, 0, 0]))
  const [uniforms, setUniforms] = useState<ShaderProps['uniforms'] | null>(null)
  const previous = useRef(scheme)

  useLayoutEffect(() => {
    const from = previous.current
    previous.current = scheme
    if (from === scheme) return
    const { innerWidth: width, innerHeight: height } = globalThis
    const scale = globalThis.devicePixelRatio || 1
    const start = wipeFront(width, height, 0)
    front.set([0, -1, 0, 0])
    setUniforms({ front, look: [scheme === 'dark' ? 1 : 0, scale, start.x * scale, start.y * scale] })
    let frame = 0
    let began: number | undefined
    const step = (now: number) => {
      began ??= now
      const progress = Math.min(1, (now - began) / WIPE_MS)
      const { ripple, circle } = wipeFront(width, height, progress)
      front.set([ripple * scale, circle * scale, progress, 0])
      if (progress < 1) frame = requestAnimationFrame(step)
      else setUniforms(null)
    }
    frame = requestAnimationFrame(step)
    return () => cancelAnimationFrame(frame)
  }, [scheme])

  return [
    scheme,
    uniforms && (
      <UI.ShaderEffect
        source={schemeWipeBackdropSource}
        uniforms={uniforms}
        style={{ position: 'absolute', top: 0, left: 0, right: 0, bottom: 0, pointerEvents: 'none' }}
      />
    ),
  ]
}

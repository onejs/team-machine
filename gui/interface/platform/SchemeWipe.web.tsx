import { type ShaderProps } from 'one'
import * as UI from 'one/ui'
import { Values } from 'one/values'
import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { flushSync } from 'react-dom'
import { schemeWipeLightSource } from './schemeWipeShader'
import { wipeFront, WIPE_MS, type Scheme } from './schemeWipeTiming'

const NAME = 'tm-scheme-wipe'

// the browser snapshots the old frame and keeps the new one live; the new frame is
// revealed through a circle that follows the shader's front.
const css = `
:root.${NAME}::view-transition-old(root) { animation: none; mix-blend-mode: normal; }
@keyframes ${NAME}-hold { to { opacity: 1; } }
:root.${NAME}::view-transition-new(root) {
  animation: ${NAME}-hold ${WIPE_MS}ms linear;
  mix-blend-mode: normal;
  clip-path: circle(var(--${NAME}-r, 0px) at var(--${NAME}-x) var(--${NAME}-y));
}
:root.${NAME}::view-transition-group(${NAME}),
:root.${NAME}::view-transition-new(${NAME}) { animation: none; }
`

export function useSchemeWipe(scheme: Scheme): [Scheme, ReactNode] {
  const [shown, setShown] = useState(scheme)
  const [front] = useState(() => Values.value<readonly [number, number, number, number]>([0, -1, 0, 0]))
  const [uniforms, setUniforms] = useState<ShaderProps['uniforms'] | null>(null)
  const running = useRef<ViewTransition | null>(null)

  useLayoutEffect(() => {
    document.documentElement.style.colorScheme = shown
  }, [shown])

  useLayoutEffect(() => {
    if (scheme === shown) return
    const root = document.documentElement
    if (!document.startViewTransition || matchMedia('(prefers-reduced-motion: reduce)').matches) {
      setShown(scheme)
      return
    }
    const scale = devicePixelRatio || 1
    const origin = wipeFront(innerWidth, innerHeight, 0)
    const look = [scheme === 'dark' ? 1 : 0, scale, origin.x * scale, origin.y * scale] as const
    front.set([0, -1, 0, 0])
    root.classList.add(NAME)
    const transition = document.startViewTransition(() =>
      flushSync(() => {
        setShown(scheme)
        setUniforms({ front, look })
      }),
    )
    running.current = transition
    let frame = 0
    // a newer flip skips this transition, which rejects ready
    void transition.ready.then(() => {
      const width = innerWidth
      const height = innerHeight
      let start: number | undefined
      let shaded = 0
      const step = (now: number) => {
        start ??= now
        const progress = Math.min(1, (now - start) / WIPE_MS)
        if (progress < 1) frame = requestAnimationFrame(step)
        const { x, y, ripple, circle } = wipeFront(width, height, progress)
        // the canvas presents a frame after the clip, so the clip trails by one frame
        // to keep the lit rim over the hard edge
        root.style.setProperty(`--${NAME}-x`, `${x}px`)
        root.style.setProperty(`--${NAME}-y`, `${y}px`)
        root.style.setProperty(`--${NAME}-r`, `${Math.max(0, progress < 1 ? shaded : circle)}px`)
        shaded = circle
        front.set([ripple * scale, circle * scale, progress, 0])
      }
      frame = requestAnimationFrame(step)
    }, () => {})
    void transition.finished.finally(() => {
      cancelAnimationFrame(frame)
      if (running.current !== transition) return
      running.current = null
      root.classList.remove(NAME)
      setUniforms(null)
    })
    return () => {
      cancelAnimationFrame(frame)
      transition.skipTransition()
    }
  }, [scheme])

  return [
    shown,
    <>
      <style>{css}</style>
      {uniforms && (
        <UI.Shader
          source={schemeWipeLightSource}
          uniforms={uniforms}
          style={{
            position: 'fixed',
            inset: 0,
            pointerEvents: 'none',
            zIndex: 2147483647,
            viewTransitionName: NAME,
          }}
        />
      )}
    </>,
  ]
}

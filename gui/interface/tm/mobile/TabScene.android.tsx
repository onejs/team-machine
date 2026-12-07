import { style, useIsFocused, useWindowSize } from 'one'
import { useCallback, useState, type ReactNode } from 'react'
import { column, fill } from '~/interface/layout'
import { usePipBottomAvoidance } from '../FloatingPip'

const scene = style(column, fill, { position: 'relative' })

export function TabScene({ children }: { children: ReactNode }) {
  const focused = useIsFocused()
  const { height } = useWindowSize()
  const [sceneBottom, setSceneBottom] = useState<number>()
  const observe = useCallback((element: HTMLDivElement | null) => {
    if (!element) return
    const observer = new ResizeObserver(() => {
      setSceneBottom(element.getBoundingClientRect().bottom)
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  usePipBottomAvoidance(sceneBottom === undefined ? 0 : Math.max(0, height - sceneBottom), focused, false)
  return <div {...scene} ref={observe}>{children}</div>
}

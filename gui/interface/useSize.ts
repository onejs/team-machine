import { useCallback } from 'react'
import { useLatestRef } from './tm/useStableCallback'

// reports an element's border box whenever its size changes
export function useSize(report?: (width: number, height: number) => void) {
  const latest = useLatestRef(report)
  return useCallback((element: Element | null) => {
    if (!element) return
    const observer = new ResizeObserver(([entry]) => {
      const box = entry?.borderBoxSize[0]
      if (box) latest.current?.(box.inlineSize, box.blockSize)
    })
    observer.observe(element, { box: 'border-box' })
    return () => observer.disconnect()
  }, [latest])
}

import { useCallback, useRef } from 'react'
import { IS_WEB } from '~/features/tm/platform'

// web: while One slides the sidebar, content that moves with the new width starts where it was
// and glides to its new place by transform, so the toggle costs one layout. matches One's slide.
const GLIDE = { duration: 240, easing: 'cubic-bezier(0.2, 0, 0, 1)' }
// one's element type leaves out the web animations api this web-only path uses
export type Animatable = HTMLElement & {
  animate(frames: { transform: string }[], options: typeof GLIDE): { onfinish: (() => void) | null; oncancel: (() => void) | null; cancel(): void }
}
const followers = new Set<HTMLElement>()
const before = new Map<HTMLElement, number>()

export function captureSidebarGlide() {
  if (!IS_WEB) return
  before.clear()
  for (const el of followers) before.set(el, el.getBoundingClientRect().left)
}

export function playSidebarGlide() {
  if (!before.size) return
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches
  for (const [el, left] of before) {
    const dx = left - el.getBoundingClientRect().left
    if (reduced || Math.abs(dx) <= 0.5) continue
    // panes between it and the split's scroller stop clipping while it glides past their edge;
    // each already sets a zero min size, so dropping the clip changes no layout
    const released: HTMLElement[] = []
    for (let parent = el.parentElement; parent; parent = parent.parentElement) {
      const { overflowX } = getComputedStyle(parent)
      if (overflowX === 'auto' || overflowX === 'scroll') break
      if (overflowX !== 'visible') released.push(parent)
    }
    for (const parent of released) parent.style.overflow = 'visible'
    const animation = (el as Animatable).animate([{ transform: `translateX(${dx}px)` }, { transform: 'none' }], GLIDE)
    animation.onfinish = animation.oncancel = () => {
      for (const parent of released) parent.style.removeProperty('overflow')
    }
  }
  before.clear()
}

// a ref callback that registers its element for the glide
export function useSidebarGlide() {
  const current = useRef<HTMLElement | null>(null)
  return useCallback((el: HTMLElement | null) => {
    if (current.current) followers.delete(current.current)
    current.current = el
    if (el && IS_WEB) followers.add(el)
  }, [])
}

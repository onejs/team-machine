import { useState } from 'react'

// mounts a long column's items a budget at a time, adding the next budget as the
// reader nears the end, so opening it lays out only its first screens. a new key
// starts over.
export function useMountAsScrolled(
  key: string,
  total: number,
  budget: number,
  size: (index: number) => number = () => 1,
) {
  const advance = (from: number) => {
    let count = from
    for (let spent = 0; count < total && spent < budget; count++) spent += size(count)
    return count
  }
  const [mounted, setMounted] = useState<{ key: string; count: number }>()
  const count = mounted?.key === key ? mounted.count : advance(0)
  const onScroll = (event: { currentTarget: HTMLElement }) => {
    const { scrollTop, clientHeight, scrollHeight } = event.currentTarget
    if (count >= total || scrollHeight - scrollTop - clientHeight > 1500) return
    setMounted({ key, count: advance(count) })
  }
  return { count, onScroll }
}

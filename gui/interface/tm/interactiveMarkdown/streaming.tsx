import { useValue, Values } from 'one/values'
import { createContext, useContext, useLayoutEffect, useMemo, useState, type ReactNode } from 'react'

// the Markdown source of a reply still streaming; a block it does not contain yet is a preview
export const StreamingMarkdownSource = createContext<string | undefined>(undefined)
const BlockStreaming = createContext(false)

export function StreamingBlock({ source, children }: { source: string; children: ReactNode }) {
  const text = useContext(StreamingMarkdownSource)
  return (
    <BlockStreaming.Provider value={text !== undefined && !text.includes(source)}>
      {children}
    </BlockStreaming.Provider>
  )
}

export function useBlockStreaming() {
  return useContext(BlockStreaming)
}

// content that mounts inside a streaming block fades in once it is ready
export function useStreamFade(ready: boolean) {
  const streaming = useContext(BlockStreaming)
  const [fades] = useState(streaming)
  const opacity = useValue(fades ? 0 : 1)
  useLayoutEffect(() => {
    if (fades && ready) {
      void opacity.setSource(Values.timing(1, { duration: 480, easing: [0.25, 0.1, 0.25, 1] }))
    }
  }, [fades, ready, opacity])
  return useMemo(() => ({ opacity }), [opacity])
}

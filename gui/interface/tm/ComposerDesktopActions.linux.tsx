import { onLinuxDesktopEvent, style, useRouter } from 'one'
import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from 'react'
import { column } from '~/interface/layout'
import { linuxNode } from '~/interface/platform/linuxNode'
import { createLibraryDraft, useDraftMenu } from './draftLibrary'

declare global {
  function __peachCall(op: 'linuxMenu', node: number, label: string, enabled: boolean, items: string[]): void
  function __peachCall(op: 'linuxDropTarget', node: number, enabled: boolean): void
}

const attachmentMenu = style(column, { width: 40, height: 34, marginLeft: 4 })

export function ComposerDesktopActions({ draft, onPick, onAddPath }: {
  draft: RefObject<string>
  onPick: () => void
  onAddPath: () => void
}) {
  const router = useRouter()
  const { items: drafts } = useDraftMenu()
  const [node, setNode] = useState<number | null>(null)
  const mount = useCallback((value: HTMLDivElement | null) => setNode(linuxNode(value)), [])
  const actions = useRef<(index: number) => void>(() => {})
  actions.current = (index) => {
    if (index === 0) onPick()
    else if (index === 1) onAddPath()
    else {
      const id = index === 2 ? createLibraryDraft(draft.current).id : drafts[index - 3]?.id
      if (id) router.push({ pathname: '/draft/[id]', params: { id } })
    }
  }

  useLayoutEffect(() => {
    if (node === null) return
    return onLinuxDesktopEvent(node, 'linuxMenuSelected', (index) => actions.current(index))
  }, [node])

  useLayoutEffect(() => {
    if (node === null) return
    __peachCall('linuxMenu', node, 'Add to message', true,
      ['Attach files', 'Add attachment path', 'New draft', ...drafts.map((item) => item.title)])
  }, [node, drafts])

  return <div {...attachmentMenu} ref={mount} />
}

export function useComposerFileDrop(
  input: RefObject<unknown>,
  onDrop: (paths: string[]) => void,
  enabled: boolean,
) {
  const callback = useRef(onDrop)
  callback.current = onDrop
  useLayoutEffect(() => {
    const node = linuxNode(input.current)
    if (node === null || !enabled) return
    const unsubscribe = onLinuxDesktopEvent(node, 'linuxFilesDropped', (paths) => callback.current(paths))
    __peachCall('linuxDropTarget', node, true)
    return () => {
      unsubscribe()
      __peachCall('linuxDropTarget', node, false)
    }
  }, [input, enabled])
}

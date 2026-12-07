import type { RefObject } from 'react'

export function ComposerDesktopActions(_props: {
  draft: RefObject<string>
  onPick: () => void
  onAddPath: () => void
}) {
  return null
}

export function useComposerFileDrop(
  _input: RefObject<unknown>,
  _onDrop: (paths: string[]) => void,
  _enabled: boolean,
) {}

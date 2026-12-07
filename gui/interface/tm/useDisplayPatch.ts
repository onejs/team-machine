import { One } from 'one'
import { useMemo } from 'react'
import type { DiffLine } from '~/features/tm/types'
import { prepareFilePatch, prepareSharedPatch } from './prepareDisplayPatch'

export function useDisplayFilePatch(lines: readonly DiffLine[], patch: string | undefined) {
  return useMemo(() => prepareFilePatch(lines, patch, One.platform !== 'web'), [lines, patch])
}

export function useDisplaySharedPatch(content: string | undefined) {
  return useMemo(() => content ? prepareSharedPatch(content, One.platform !== 'web') : null, [content])
}

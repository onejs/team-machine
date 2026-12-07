import type { DiffLine } from '~/features/tm/types'
import { prepareFilePatch, prepareSharedPatch } from './prepareDisplayPatch'

export async function filePatchInBackground(lines: readonly DiffLine[], patch: string | undefined) {
  'use background'
  return prepareFilePatch(lines, patch, true)
}

export async function sharedPatchInBackground(patch: string) {
  'use background'
  return prepareSharedPatch(patch, true)
}

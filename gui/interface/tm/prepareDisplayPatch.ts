import type { DiffLine } from '~/features/tm/types'
import { diffLinesToPatch, splitPatchForNativeDiff, splitUnifiedPatchFiles } from './diffPatch'

export function prepareFilePatch(lines: readonly DiffLine[], rawPatch: string | undefined, native: boolean) {
  const patch = diffLinesToPatch(lines, rawPatch)
  return patch ? native ? splitPatchForNativeDiff(patch) : [patch] : null
}

export function prepareSharedPatch(patch: string, native: boolean) {
  return splitUnifiedPatchFiles(patch)?.map((section) => ({
    path: section.path,
    chunks: section.hasHunks
      ? native ? splitPatchForNativeDiff(section.patch) : [section.patch]
      : undefined,
    metadata: section.hasHunks ? undefined : section.patch,
  })) ?? null
}

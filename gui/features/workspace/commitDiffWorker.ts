import type { ApiCommitDiff } from '../tm/api'
import { changeSetFilesToFiles } from './changeModel'

export async function parseCommitDiffInBackground(files: ApiCommitDiff['files']) {
  'use background'
  return changeSetFilesToFiles(files)
}

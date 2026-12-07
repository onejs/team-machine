import { nativeUpdates } from '~/native-updates'
import { walkReleaseNotesChain, type ReleaseNote } from './ota-whats-new'

// Fetch the "What's New" notes the publish script (scripts/ota-publish.ts) stored
// in R2 and the OTA worker (gui/ota/worker.ts) serves at /notes/<platform>/<rv>/<sha>.
// Each note links to the prior release via previousGitCommit, so we walk the chain
// newest→oldest from the running commit back to the last release the user saw —
// covering any releases they skipped.

async function fetchOne(
  base: string,
  platform: string,
  runtimeVersion: string,
  gitCommit: string
): Promise<ReleaseNote | null> {
  const res = await fetch(`${base}/notes/${platform}/${runtimeVersion}/${gitCommit}`)
  if (res.status === 404) return null
  if (!res.ok) throw new Error(`release notes fetch failed ${res.status}`)
  const note = (await res.json()) as ReleaseNote
  if (note.runtimeVersion !== runtimeVersion) {
    throw new Error('release notes do not match the running runtime')
  }
  return note
}

const MAX_RELEASES = 10

export async function fetchReleaseNotesChain(
  platform: string,
  runtimeVersion: string,
  fromCommit: string,
  toCommit: string
): Promise<ReleaseNote[]> {
  const base = nativeUpdates.url
  const notes = await walkReleaseNotesChain({
    fromCommit,
    toCommit,
    maxReleases: MAX_RELEASES,
    loadNote: (gitCommit) => fetchOne(base, platform, runtimeVersion, gitCommit),
  })
  if (fromCommit !== toCommit && notes.length === 0) {
    throw new Error('release notes for the running commit are unavailable')
  }
  return notes
}

// changelog walks newest→oldest until a note has no predecessor, ignoring last-seen.
export async function fetchRecentReleaseNotes(
  platform: string,
  runtimeVersion: string,
  toCommit: string
): Promise<ReleaseNote[]> {
  const base = nativeUpdates.url
  return walkReleaseNotesChain({
    fromCommit: '',
    toCommit,
    maxReleases: MAX_RELEASES,
    loadNote: (gitCommit) => fetchOne(base, platform, runtimeVersion, gitCommit),
  })
}

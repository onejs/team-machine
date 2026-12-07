export type ReleaseCommit = { readonly sha: string; readonly subject: string }

export type ReleaseNote = {
  readonly gitCommit: string
  readonly previousGitCommit: string | null
  readonly runtimeVersion: string
  readonly appVersion: string | null
  readonly publishedAt: string
  readonly commits: readonly ReleaseCommit[]
}

export type BuildReleaseNotes = {
  readonly history: readonly { readonly sha: string; readonly parents: readonly string[] }[]
  readonly commits: readonly ReleaseCommit[]
  readonly publishedAt: string
}

export function sliceBuildReleaseNotes(
  build: BuildReleaseNotes,
  fromCommit: string,
  toCommit: string,
  version: Pick<ReleaseNote, 'appVersion' | 'runtimeVersion'>
): { notes: readonly ReleaseNote[]; hasBaseline: boolean } {
  // git log orders descendants before their parents, so one pass finds the old
  // build's ancestors even when a merge brought in commits with earlier dates.
  const previous = new Set([fromCommit])
  const current = new Set<string>()
  let hasBaseline = false
  for (const { sha, parents } of build.history) {
    current.add(sha)
    if (sha === fromCommit) hasBaseline = true
    if (previous.has(sha)) for (const parent of parents) previous.add(parent)
  }
  const commits = hasBaseline
    ? build.commits.filter(({ sha }) => current.has(sha) && !previous.has(sha))
    : build.commits
  return {
    hasBaseline,
    notes: commits.length === 0 ? [] : [{
      ...version,
      gitCommit: toCommit,
      previousGitCommit: hasBaseline ? fromCommit : null,
      publishedAt: build.publishedAt,
      commits,
    }],
  }
}

export async function walkReleaseNotesChain({
  fromCommit,
  toCommit,
  loadNote,
  maxReleases = 10,
}: {
  readonly fromCommit: string
  readonly toCommit: string
  readonly loadNote: (gitCommit: string) => Promise<ReleaseNote | null>
  readonly maxReleases?: number
}): Promise<ReleaseNote[]> {
  const out: ReleaseNote[] = []
  const seen = new Set<string>()
  let cursor: string | null = toCommit
  for (let i = 0; i < maxReleases && cursor && cursor !== fromCommit; i++) {
    if (seen.has(cursor)) break
    seen.add(cursor)
    const note = await loadNote(cursor)
    if (!note) break
    if (note.gitCommit !== cursor) throw new Error('release notes do not match the requested commit')
    out.push(note)
    cursor = note.previousGitCommit
  }
  return out
}

export interface ResolveWhatsNewDeps {
  readonly runningCommit: string | null
  readonly getLastSeen: () => Promise<string | null>
  readonly setLastSeen: (commit: string) => Promise<void>
  readonly readBuildNotes?: (
    fromCommit: string,
    toCommit: string
  ) => ReturnType<typeof sliceBuildReleaseNotes>
  readonly fetchNotes?: (fromCommit: string, toCommit: string) => Promise<readonly ReleaseNote[]>
  readonly logError?: (err: unknown) => void
}

export type WhatsNewOutcome =
  | { readonly kind: 'none' }
  | { readonly kind: 'baseline' }
  | { readonly kind: 'show'; readonly notes: readonly ReleaseNote[]; readonly commit: string }

export async function loadChangelogNotes(deps: {
  readonly runningCommit: string | null
  readonly readBuildNotes?: ResolveWhatsNewDeps['readBuildNotes']
  readonly fetchNotes?: (toCommit: string) => Promise<readonly ReleaseNote[]>
  readonly logError?: (err: unknown) => void
}): Promise<readonly ReleaseNote[]> {
  const running = deps.runningCommit
  if (!running) return []
  try {
    // 'none' is never a real git sha, so an embedded build returns its full gui interval.
    const build = deps.readBuildNotes?.('none', running)
    let notes = build?.notes ?? []
    if (deps.fetchNotes) {
      try {
        const remote = await deps.fetchNotes(running)
        if (remote.length > 0) notes = remote
      } catch (err) {
        if (notes.length === 0) throw err
      }
    }
    return notes.filter((note) => note.commits.length > 0)
  } catch (err) {
    deps.logError?.(err)
    throw err
  }
}

export async function resolveWhatsNew(deps: ResolveWhatsNewDeps): Promise<WhatsNewOutcome> {
  const running = deps.runningCommit
  if (!running) return { kind: 'none' }

  try {
    const lastSeen = await deps.getLastSeen()
    if (lastSeen === running) return { kind: 'none' }

    if (lastSeen == null) {
      await deps.setLastSeen(running)
      return { kind: 'baseline' }
    }

    const build = deps.readBuildNotes?.(lastSeen, running)
    let notes = build?.notes ?? []
    if (deps.fetchNotes) {
      try {
        const remote = await deps.fetchNotes(lastSeen, running)
        // an embedded baseline may fall inside a worker release's range
        if (!build?.hasBaseline || remote.at(-1)?.previousGitCommit === lastSeen) {
          notes = remote.length > 0 ? remote : notes
        }
      } catch (err) {
        if (!build?.hasBaseline && notes.length === 0) throw err
      }
    }
    const changed = notes.filter((note) => note.commits.length > 0)
    if (changed.length > 0) return { kind: 'show', notes: changed, commit: running }
    await deps.setLastSeen(running)
    return { kind: 'none' }
  } catch (err) {
    deps.logError?.(err)
    return { kind: 'none' }
  }
}

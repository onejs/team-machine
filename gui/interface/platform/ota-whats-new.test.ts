import {
  loadChangelogNotes,
  resolveWhatsNew,
  sliceBuildReleaseNotes,
  walkReleaseNotesChain,
  type BuildReleaseNotes,
  type ReleaseNote,
  type ResolveWhatsNewDeps,
} from './ota-whats-new'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`OTA_WHATS_NEW_FAIL ${message}`)
    process.exit(1)
  }
}

function note(gitCommit: string, previousGitCommit: string | null): ReleaseNote {
  return {
    gitCommit,
    previousGitCommit,
    runtimeVersion: '49',
    appVersion: '1.0.0',
    publishedAt: '2026-06-27T00:00:00.000Z',
    commits: [{ sha: `${gitCommit}a`, subject: `change in ${gitCommit}` }],
  }
}

type State = { stored: string | null; fetched: number; setCalls: string[] }

function deps(over: Partial<ResolveWhatsNewDeps> & { state: State }): ResolveWhatsNewDeps {
  const s = over.state
  return {
    // 'runningCommit' in over (not ??) so an explicit null isn't coerced to 'NEW'
    runningCommit: 'runningCommit' in over ? (over.runningCommit ?? null) : 'NEW',
    getLastSeen: over.getLastSeen ?? (async () => s.stored),
    setLastSeen:
      over.setLastSeen ??
      (async (c) => {
        s.stored = c
        s.setCalls.push(c)
      }),
    readBuildNotes: over.readBuildNotes,
    fetchNotes: 'fetchNotes' in over
      ? over.fetchNotes
      : async () => {
        s.fetched++
        return [note('NEW', 'OLD')]
      },
    logError: over.logError,
  }
}

// untracked bundle → nothing happens, no storage touched
{
  const s: State = { stored: null, fetched: 0, setCalls: [] }
  const out = await resolveWhatsNew(deps({ state: s, runningCommit: null }))
  assert(out.kind === 'none', 'no running commit → none')
  assert(s.fetched === 0 && s.setCalls.length === 0, 'no running commit does no work')
}

// first launch on an OTA-tracked build (nothing stored) → record baseline, no sheet.
// The greet starts on the next OTA, when there is a stored commit to diff from.
{
  const s: State = { stored: null, fetched: 0, setCalls: [] }
  const out = await resolveWhatsNew(deps({ state: s, runningCommit: 'NEW' }))
  assert(out.kind === 'baseline', 'first tracked commit → baseline')
  assert(s.fetched === 0, 'baseline never fetches notes')
  assert(s.stored === 'NEW' && s.setCalls.length === 1, 'baseline records running commit')
}

// already greeted for this exact commit → none, no fetch
{
  const s: State = { stored: 'NEW', fetched: 0, setCalls: [] }
  const out = await resolveWhatsNew(deps({ state: s, runningCommit: 'NEW' }))
  assert(out.kind === 'none', 'same commit → none')
  assert(s.fetched === 0 && s.setCalls.length === 0, 'same commit does nothing')
}

// commit changed since last-seen → fetch notes, show sheet, acknowledge on dismissal
{
  const s: State = { stored: 'OLD', fetched: 0, setCalls: [] }
  let fromArg = ''
  let toArg = ''
  const out = await resolveWhatsNew(
    deps({
      state: s,
      runningCommit: 'NEW',
      fetchNotes: async (from, to) => {
        s.fetched++
        fromArg = from
        toArg = to
        return [note('NEW', 'OLD')]
      },
    })
  )
  assert(out.kind === 'show', 'changed commit with notes → show')
  assert(out.kind === 'show' && out.notes.length === 1, 'one release shown')
  assert(fromArg === 'OLD' && toArg === 'NEW', 'fetch walks from last-seen to running')
  assert(out.kind === 'show' && out.commit === 'NEW', 'sheet carries the commit to acknowledge')
  assert(s.stored === 'OLD', 'presenting the sheet leaves the commit unacknowledged')
}

// the previous embedded build was a non-gui commit. a later merge brought in
// a gui commit that predates it but was absent from the old build.
{
  const build: BuildReleaseNotes = {
    history: [
      { sha: 'NEW', parents: ['OLD', 'FIX'] },
      { sha: 'FIX', parents: ['PREVIOUS'] },
      { sha: 'OLD', parents: ['PREVIOUS'] },
      { sha: 'PREVIOUS', parents: [] },
    ],
    commits: [
      { sha: 'FIX', subject: 'New GUI fix' },
      { sha: 'PREVIOUS', subject: 'Already shipped GUI change' },
    ],
    publishedAt: '2026-11-23T00:00:00Z',
  }
  const s: State = { stored: null, fetched: 0, setCalls: [] }
  const previous = deps({ state: s, runningCommit: 'OLD', fetchNotes: undefined })
  const current = deps({
    state: s,
    fetchNotes: undefined,
    readBuildNotes: (from, to) => sliceBuildReleaseNotes(build, from, to, {
      appVersion: '1.0.0',
      runtimeVersion: '49',
    }),
  })
  assert((await resolveWhatsNew(previous)).kind === 'baseline', 'first embedded launch sets baseline')
  const reopened = await resolveWhatsNew(current)
  assert(
    reopened.kind === 'show' && reopened.notes[0].commits.map(({ sha }) => sha).join() === 'FIX',
    'embedded upgrade shows only GUI commits introduced since the old build'
  )
  const complete = note('NEW', 'OLD')
  const online = await resolveWhatsNew({ ...current, fetchNotes: async () => [complete] })
  assert(online.kind === 'show' && online.notes[0] === complete, 'complete OTA chain wins')
  const partial = await resolveWhatsNew({
    ...current,
    fetchNotes: async () => [note('NEW', 'PREVIOUS')],
  })
  assert(
    partial.kind === 'show' && partial.notes[0].commits[0].sha === 'FIX',
    'embedded interval avoids an OTA chain that skips the installed baseline'
  )
  const offline = await resolveWhatsNew({
    ...current,
    fetchNotes: async () => { throw new Error('offline') },
  })
  assert(
    offline.kind === 'show' && offline.notes[0].commits[0].sha === 'FIX',
    'OTA bundle falls back to its own notes offline'
  )
  if (reopened.kind === 'show') await current.setLastSeen(reopened.commit)
  assert((await resolveWhatsNew(current)).kind === 'none', 'acknowledged embedded build stays dismissed')
}

// an OTA can publish from a commit with no GUI changes.
{
  const s: State = { stored: 'OLD', fetched: 0, setCalls: [] }
  const out = await resolveWhatsNew(
    deps({
      state: s,
      runningCommit: 'NEW',
      fetchNotes: async () => [{ ...note('NEW', 'OLD'), commits: [] }],
    })
  )
  assert(out.kind === 'none', 'release without GUI changes does not open a sheet')
  assert(s.stored === 'NEW', 'empty release advances last-seen')
}

{
  const s: State = { stored: 'OLD', fetched: 0, setCalls: [] }
  const out = await resolveWhatsNew(deps({
    state: s,
    fetchNotes: (fromCommit, toCommit) => walkReleaseNotesChain({
      fromCommit,
      toCommit,
      loadNote: async () => note('OTHER', 'OLD'),
    }),
  }))
  assert(out.kind === 'none' && s.stored === 'OLD', 'wrong OTA note neither shows nor advances the baseline')
}

// fetch throws (worker down) → none, last-seen NOT advanced so we retry next launch
{
  const s: State = { stored: 'OLD', fetched: 0, setCalls: [] }
  let logged = 0
  const out = await resolveWhatsNew(
    deps({
      state: s,
      runningCommit: 'NEW',
      fetchNotes: async () => {
        throw new Error('network')
      },
      logError: () => {
        logged++
      },
    })
  )
  assert(out.kind === 'none', 'thrown fetch → none')
  assert(logged === 1, 'thrown fetch is logged')
  assert(s.stored === 'OLD' && s.setCalls.length === 0, 'thrown fetch does NOT advance last-seen')
}

// release-note chain walks newest→oldest and stops before the user's last-seen commit
{
  const loaded: string[] = []
  const notes = await walkReleaseNotesChain({
    fromCommit: 'A',
    toCommit: 'C',
    loadNote: async (gitCommit) => {
      loaded.push(gitCommit)
      if (gitCommit === 'C') return note('C', 'B')
      if (gitCommit === 'B') return note('B', 'A')
      return null
    },
  })
  assert(loaded.join(',') === 'C,B', 'chain loads newest to oldest')
  assert(notes.map((n) => n.gitCommit).join(',') === 'C,B', 'chain returns newest to oldest')
}

// missing links stop the walk cleanly
{
  const loaded: string[] = []
  const notes = await walkReleaseNotesChain({
    fromCommit: 'A',
    toCommit: 'C',
    loadNote: async (gitCommit) => {
      loaded.push(gitCommit)
      if (gitCommit === 'C') return note('C', 'B')
      return null
    },
  })
  assert(loaded.join(',') === 'C,B', 'missing link is attempted once')
  assert(notes.map((n) => n.gitCommit).join(',') === 'C', 'missing link stops after loaded notes')
}

// malformed cycles stop before duplicating a release section
{
  const loaded: string[] = []
  const notes = await walkReleaseNotesChain({
    fromCommit: 'A',
    toCommit: 'C',
    loadNote: async (gitCommit) => {
      loaded.push(gitCommit)
      if (gitCommit === 'C') return note('C', 'B')
      if (gitCommit === 'B') return note('B', 'C')
      return null
    },
  })
  assert(loaded.join(',') === 'C,B', 'cycle stops before reloading C')
  assert(notes.map((n) => n.gitCommit).join(',') === 'C,B', 'cycle returns each note once')
}

// cap bounds unexpectedly long chains
{
  const loaded: string[] = []
  const notes = await walkReleaseNotesChain({
    fromCommit: 'A',
    toCommit: 'D',
    maxReleases: 2,
    loadNote: async (gitCommit) => {
      loaded.push(gitCommit)
      if (gitCommit === 'D') return note('D', 'C')
      if (gitCommit === 'C') return note('C', 'B')
      if (gitCommit === 'B') return note('B', 'A')
      return null
    },
  })
  assert(loaded.join(',') === 'D,C', 'cap limits fetches')
  assert(notes.map((n) => n.gitCommit).join(',') === 'D,C', 'cap limits returned notes')
}

{
  const notes = await loadChangelogNotes({ runningCommit: null, fetchNotes: async () => [note('NEW', 'OLD')] })
  assert(notes.length === 0, 'changelog with no running commit is empty')
}

{
  const notes = await loadChangelogNotes({
    runningCommit: 'NEW',
    fetchNotes: async (to) => {
      assert(to === 'NEW', 'changelog fetch walks the running commit')
      return [note('NEW', 'OLD')]
    },
  })
  assert(notes.length === 1 && notes[0].gitCommit === 'NEW', 'changelog returns fetched notes')
}

{
  const build: BuildReleaseNotes = {
    history: [
      { sha: 'NEW', parents: ['OLD'] },
      { sha: 'OLD', parents: [] },
    ],
    commits: [{ sha: 'NEW', subject: 'Shown in changelog' }],
    publishedAt: '2026-11-25T00:00:00Z',
  }
  const notes = await loadChangelogNotes({
    runningCommit: 'NEW',
    readBuildNotes: (from, to) => sliceBuildReleaseNotes(build, from, to, {
      appVersion: '1.0.0',
      runtimeVersion: '49',
    }),
    fetchNotes: async () => [],
  })
  assert(notes.length === 1 && notes[0].commits[0].subject === 'Shown in changelog', 'changelog falls back to embedded notes')
}

{
  let logged = 0
  let threw = false
  try {
    await loadChangelogNotes({
      runningCommit: 'NEW',
      fetchNotes: async () => {
        throw new Error('offline')
      },
      logError: () => {
        logged++
      },
    })
  } catch {
    threw = true
  }
  assert(threw && logged === 1, 'changelog fetch failure throws after logging')
}

{
  const notes = await loadChangelogNotes({
    runningCommit: 'NEW',
    fetchNotes: async () => [{ ...note('NEW', 'OLD'), commits: [] }],
  })
  assert(notes.length === 0, 'changelog hides releases with no gui commits')
}

console.log(`OTA_WHATS_NEW_PASS cases=${cases}`)

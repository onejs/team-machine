// Compute the per-release "What's New" notes attached to an OTA publish.
//
// The OTA ships ONLY gui changes (the workflow triggers on gui/**, the bundle is
// the JS app), so the notes reflect `git log <previousOtaCommit>..<thisCommit>`
// scoped to gui/ — Rust/daemon commits that aren't in the JS bundle are excluded
// on purpose. The result is uploaded to R2 as notes-<sha>.json and linked to the
// prior release via previousGitCommit so the app can walk the chain across any
// releases the user skipped. Pure (the git runner is injected) so it unit-tests.

import type { BuildReleaseNotes } from '../interface/platform/ota-whats-new'

const FIELD_SEP = '\x1f'

// `git` is a runner: (args:string[]) => string (trimmed stdout), throws on
// non-zero exit — exactly the execFileSync wrapper ota-publish.ts already has.
type GitRunner = (args: string[]) => string

function isAncestor(git: GitRunner, ancestor: string | null, descendant: string) {
  if (!ancestor) return false
  try {
    git(['merge-base', '--is-ancestor', ancestor, descendant])
    return true
  } catch {
    // not an ancestor (exit 1), or an unknown/force-pushed sha (exit 128)
    return false
  }
}

function gitLogSubjects(git: GitRunner, range: string | null, maxCommits: number) {
  const args = ['log', `--max-count=${maxCommits}`, '--no-merges', `--pretty=format:%H${FIELD_SEP}%s`]
  if (range) args.push(range)
  // scope to the cwd (gui/) — these are the changes that actually shipped in the bundle
  args.push('--', '.')
  const out = git(args)
  if (!out) return []
  return out
    .split('\n')
    .filter(Boolean)
    .flatMap((line) => {
      const i = line.indexOf(FIELD_SEP)
      const subject = displaySubject(line.slice(i + 1))
      return subject ? [{ sha: line.slice(0, i), subject }] : []
    })
}

// These subjects are written by many different agents and land verbatim in the
// What's New sheet a person reads. One commit arrived with its whole body pasted
// into the subject as literal backslash-n escapes, which rendered as a wall of
// text with "\n\n" printed through it. git's %s is already one line, so this is
// about escapes that are two characters rather than real newlines.
// a conventional-commit subject reads as a plain sentence: no type, scope or
// [tag] prefix, capitalized and ended. types that change nothing a person can
// see stay out of the sheet.
const SUBJECT_MAX = 120
const CONVENTIONAL_PREFIX_RE = /^(\w+)(?:\([^)]*\))?!?:\s*/
const TAG_PREFIX_RE = /^(?:\[[^\]]*\]\s*)+/
const UNSEEN_TYPES = new Set(['build', 'chore', 'ci', 'docs', 'refactor', 'style', 'test', 'tests'])
function displaySubject(subject: string): string | undefined {
  const flattened = subject.replace(/\\[rn]/g, ' ').replace(/\s+/g, ' ').trim()
  const type = CONVENTIONAL_PREFIX_RE.exec(flattened)?.[1]?.toLowerCase()
  if (type && UNSEEN_TYPES.has(type)) return undefined
  const text = flattened.replace(CONVENTIONAL_PREFIX_RE, '').replace(TAG_PREFIX_RE, '')
  if (!text) return undefined
  // only an all-lowercase first word is capitalized, so iPhone and SDK keep their case
  const sentence = /^[a-z]+\b/.test(text) ? text[0]!.toUpperCase() + text.slice(1) : text
  if (sentence.length > SUBJECT_MAX) return `${sentence.slice(0, SUBJECT_MAX - 1).trimEnd()}…`
  return /[.!?…]$/.test(sentence) ? sentence : `${sentence}.`
}

// a store build carries the App Store's own What's New text in place of commit subjects
export function buildReleaseNotesEnvironment(git: GitRunner, gitSha: string, storeText?: string) {
  if (storeText !== undefined) {
    const commits = storeText.split('\n').flatMap((line, index) => line.startsWith('- ') ? [{ sha: `line-${index}`, subject: line.slice(2).trim() }] : [])
    if (!commits.length) throw new Error('The store notes have no lines')
    const notes: BuildReleaseNotes = { history: [], commits, publishedAt: git(['show', '-s', '--format=%cI', gitSha]) }
    return { __TM_BUILD_COMMIT__: gitSha, __TM_BUILD_NOTES__: JSON.stringify(notes) }
  }
  const history = git([
    'log', '--topo-order', '--max-count=256', '--format=%H%x1f%P', gitSha,
  ]).split('\n').map((line) => {
    const [sha, parents] = line.split(FIELD_SEP)
    return { sha, parents: parents ? parents.split(' ') : [] }
  })
  const notes: BuildReleaseNotes = {
    // keep merge and non-gui shas as boundaries, even when they have no subject
    history,
    commits: gitLogSubjects(git, gitSha, 25),
    publishedAt: git(['show', '-s', '--format=%cI', gitSha]),
  }
  return { __TM_BUILD_COMMIT__: gitSha, __TM_BUILD_NOTES__: JSON.stringify(notes) }
}

export function computeReleaseNotes({
  git,
  gitSha,
  runtimeVersion,
  previousGitCommit,
  publishedAt,
  appVersion = null,
  maxCommits = 40,
}: {
  git: GitRunner
  gitSha: string
  runtimeVersion: string
  previousGitCommit: string | null
  publishedAt: string
  appVersion?: string | null
  maxCommits?: number
}) {
  // only diff from the previous OTA when it's a real ancestor of this commit; a
  // first publish (no previous) or a non-linear history falls back to a capped
  // recent window so the sheet still has something meaningful to show.
  const linear = isAncestor(git, previousGitCommit, gitSha)
  const range = linear ? `${previousGitCommit}..${gitSha}` : gitSha
  const commits = gitLogSubjects(git, range, maxCommits)
  return {
    gitCommit: gitSha,
    previousGitCommit: linear ? previousGitCommit : null,
    runtimeVersion,
    appVersion,
    publishedAt,
    commits,
  }
}

import { computeReleaseNotes } from './ota-release-notes.ts'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`OTA_NOTES_FAIL ${message}`)
    process.exit(1)
  }
}

// a fake git runner: knows an ancestor relation and a fixed log. mirrors the
// execFileSync wrapper (throws on a non-zero exit, e.g. merge-base --is-ancestor
// returning 1 for "not an ancestor").
type LogRow = { sha: string; subject: string }
function fakeGit({ ancestors = {}, log = [] }: { ancestors?: Record<string, boolean>; log?: LogRow[] | ((range: string | null, args: string[]) => LogRow[]) }) {
  return (args: string[]) => {
    if (args[0] === 'merge-base' && args[1] === '--is-ancestor') {
      const key = `${args[2]}..${args[3]}`
      if (ancestors[key]) return ''
      const err = new Error(`not an ancestor: ${key}`)
      throw err
    }
    if (args[0] === 'log') {
      const range = args.find((a) => a.includes('..')) || null
      const rows = typeof log === 'function' ? log(range, args) : log
      return rows.map((r) => `${r.sha}\x1f${r.subject}`).join('\n')
    }
    throw new Error(`unexpected git ${args.join(' ')}`)
  }
}

// normal case: previous is an ancestor → diff range used, previousGitCommit kept
{
  const git = fakeGit({
    ancestors: { 'PREV..HEAD': true },
    log: (range) => {
      assert(range === 'PREV..HEAD', 'uses prev..HEAD range when linear')
      return [
        { sha: 'aaa', subject: 'fix(mobile): collapse composer' },
        { sha: 'bbb', subject: 'feat: whats new sheet' },
      ]
    },
  })
  const notes = computeReleaseNotes({
    git,
    gitSha: 'HEAD',
    runtimeVersion: '49',
    previousGitCommit: 'PREV',
    publishedAt: '2026-06-27T00:00:00.000Z',
    appVersion: '1.0.0',
  })
  assert(notes.gitCommit === 'HEAD', 'gitCommit set')
  assert(notes.previousGitCommit === 'PREV', 'previousGitCommit kept when linear')
  assert(notes.runtimeVersion === '49', 'runtimeVersion set')
  assert(notes.appVersion === '1.0.0', 'appVersion set')
  assert(notes.commits.length === 2, 'two commits')
  assert(notes.commits[0].subject === 'Collapse composer.', 'first subject reads as a sentence')
  assert(notes.commits[1].sha === 'bbb', 'second sha parsed')
}

// first publish: no previous commit → falls back to a capped recent window, null prev
{
  const git = fakeGit({
    ancestors: {},
    log: (range) => {
      assert(range === null, 'no range on first publish (capped recent log)')
      return [{ sha: 'ccc', subject: 'initial gui release' }]
    },
  })
  const notes = computeReleaseNotes({
    git,
    gitSha: 'HEAD',
    runtimeVersion: '49',
    previousGitCommit: null,
    publishedAt: 'now',
  })
  assert(notes.previousGitCommit === null, 'previousGitCommit null on first publish')
  assert(notes.appVersion === null, 'appVersion defaults null')
  assert(notes.commits.length === 1, 'one commit on first publish')
}

// previous commit exists but is NOT an ancestor (force-push / unknown sha) →
// treated like a first publish: capped recent window, previousGitCommit null
{
  const git = fakeGit({
    ancestors: {}, // GONE..HEAD not present → merge-base throws → not linear
    log: (range) => {
      assert(range === null, 'falls back to capped log when prev is not an ancestor')
      return [{ sha: 'ddd', subject: 'recent change' }]
    },
  })
  const notes = computeReleaseNotes({
    git,
    gitSha: 'HEAD',
    runtimeVersion: '49',
    previousGitCommit: 'GONE',
    publishedAt: 'now',
  })
  assert(notes.previousGitCommit === null, 'non-ancestor previous coerced to null')
  assert(notes.commits.length === 1, 'still returns a recent window')
}

// empty log (no gui commits in range) → empty commits, no crash
{
  const git = fakeGit({ ancestors: { 'PREV..HEAD': true }, log: [] })
  const notes = computeReleaseNotes({
    git,
    gitSha: 'HEAD',
    runtimeVersion: '49',
    previousGitCommit: 'PREV',
    publishedAt: 'now',
  })
  assert(notes.commits.length === 0, 'empty range yields no commits')
}

// a subject carrying its whole body as literal backslash-n escapes is flattened
// and capped, so the What's New sheet cannot render a wall of text with "\n\n"
// printed through it. this really happened on runtimeVersion 58.
{
  const body = 'x'.repeat(400)
  const git = fakeGit({
    ancestors: { 'PREV..HEAD': true },
    log: () => [
      { sha: 'aaa', subject: `fix(gui): replace patches\\n\\nVerified:\\n- ${body}` },
      { sha: 'bbb', subject: '  spaced   out   subject  ' },
    ],
  })
  const notes = computeReleaseNotes({
    git,
    gitSha: 'HEAD',
    runtimeVersion: '58',
    previousGitCommit: 'PREV',
    publishedAt: 'now',
  })
  const first = notes.commits[0].subject
  assert(!first.includes('\\n'), 'literal escapes are flattened out of the subject')
  assert(first.length <= 120, `subject capped, got ${first.length}`)
  assert(first.startsWith('Replace patches Verified:'), 'leading text survives')
  assert(first.endsWith('…'), 'a truncated subject is marked')
  assert(notes.commits[1].subject === 'Spaced out subject.', 'whitespace collapsed and trimmed')
}

// conventional-commit subjects read as plain sentences, and commits nobody can
// see in the app stay out of the sheet.
{
  const git = fakeGit({
    ancestors: { 'PREV..HEAD': true },
    log: () => [
      { sha: 'aaa', subject: 'fix(gui): [phone-build] keep the bubble for messages that have a sender' },
      { sha: 'bbb', subject: 'chore(gui): bump deps' },
      { sha: 'ccc', subject: 'feat!: iPhone keeps its Feed filter.' },
      { sha: 'ddd', subject: 'test: cover the parser' },
      { sha: 'eee', subject: 'Plain subject without a type' },
    ],
  })
  const notes = computeReleaseNotes({ git, gitSha: 'HEAD', runtimeVersion: '60', previousGitCommit: 'PREV', publishedAt: 'now' })
  const subjects = notes.commits.map((commit) => commit.subject)
  assert(
    JSON.stringify(subjects) === JSON.stringify([
      'Keep the bubble for messages that have a sender.',
      'iPhone keeps its Feed filter.',
      'Plain subject without a type.',
    ]),
    `sentences, got ${JSON.stringify(subjects)}`,
  )
}

console.log(`OTA_NOTES_PASS cases=${cases}`)

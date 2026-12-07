import {
  CODE_SPLIT_DIFF_MIN_WINDOW_WIDTH,
  diffLinesToPatch,
  patchHasHunks,
  resolveCodeDiffLayout,
  splitPatchForNativeDiff,
  splitUnifiedPatchFiles,
} from './diffPatch'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

assert(patchHasHunks('@@ -1,2 +1,3 @@\n-old\n+new'), 'recognizes unified hunk header')
assert(!patchHasHunks('plain text without hunks'), 'rejects plain text')

assert(diffLinesToPatch([]) === null, 'empty diff returns null')
const raw = '@@ -10,2 +10,3 @@ function demo()\n-  return 1\n+  return 2'
assert(
  diffLinesToPatch([{ kind: 'ctx', text: 'ignored' }], raw) === raw,
  'prefers raw patch when it carries hunks',
)

const fromLines = diffLinesToPatch([
  { kind: 'hunk', text: '@@ -4,2 +4,2 @@' },
  { kind: 'del', text: 'const a = 1' },
  { kind: 'add', text: 'const a = 2' },
  { kind: 'ctx', text: 'export { a }' },
])
assert(
  fromLines === '@@ -4,2 +4,2 @@\n-const a = 1\n+const a = 2\n export { a }',
  `unexpected reconstructed patch: ${fromLines}`,
)

const hunkless = diffLinesToPatch([
  { kind: 'del', text: 'old()' },
  { kind: 'add', text: 'new()' },
  { kind: 'ctx', text: 'keep()' },
])
assert(
  hunkless === '@@ -1,2 +1,2 @@\n-old()\n+new()\n keep()',
  `unexpected hunkless patch: ${hunkless}`,
)

const multiFileGit = [
  'diff --git a/src/a.ts b/src/a.ts',
  '--- a/src/a.ts',
  '+++ b/src/a.ts',
  '@@ -1,1 +1,1 @@',
  '-const a = 1',
  '+const a = 2',
  'diff --git a/src/old.ts b/src/new.ts',
  'similarity index 100%',
  'rename from src/old.ts',
  'rename to src/new.ts',
].join('\n')
const sections = splitUnifiedPatchFiles(multiFileGit)
assert(sections?.length === 2, `expected 2 sections, got ${sections?.length}`)
assert(sections?.[0]?.path === 'src/a.ts' && sections[0].hasHunks, 'first section keeps path and hunks')
assert(sections?.[1]?.path === 'src/new.ts' && !sections[1].hasHunks, 'rename-only section preserved without hunks')

const nonGitMulti = '--- a/one.ts\n+++ b/one.ts\n@@ -1 +1 @@\n-1\n+2\n--- a/two.ts\n+++ b/two.ts\n@@ -1 +1 @@\n-3\n+4'
assert(splitUnifiedPatchFiles(nonGitMulti) === null, 'non-git multi-file patch falls back to raw monospace')

const trailingSpaceGit = 'diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1,1 +1,2 @@\n+next  \n \n'
const trailingSections = splitUnifiedPatchFiles(trailingSpaceGit)
assert(
  trailingSections?.[0]?.patch.endsWith('+next  \n '),
  `preserves trailing spaces and empty context line: ${JSON.stringify(trailingSections?.[0]?.patch)}`,
)

const inHunkMarkers = '--- a/doc.md\n+++ b/doc.md\n@@ -1,2 +1,2 @@\n--- old\n+++ new\n keep'
const markerSections = splitUnifiedPatchFiles(inHunkMarkers)
assert(markerSections?.length === 1 && markerSections[0]?.path === 'doc.md', 'in-hunk --- / +++ not treated as second file header')

const headerlessMarkers = '@@ -1 +1 @@\n--- old\n+++ new'
const headerlessSections = splitUnifiedPatchFiles(headerlessMarkers)
assert(
  headerlessSections?.length === 1 && headerlessSections[0]?.path === '',
  `headerless hunk must not extract fake path from +++ line: ${JSON.stringify(headerlessSections)}`,
)

const smallPatch = '@@ -1,2 +1,2 @@\n-old\n+new\n keep'
assert(splitPatchForNativeDiff(smallPatch).length === 1, 'small patch stays single chunk')

const bigBody = Array.from({ length: 350 }, (_, idx) => (idx % 3 === 0 ? `+added ${idx}` : ` ctx ${idx}`))
const bigPatch = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -10,233 +10,350 @@\n${bigBody.join('\n')}`
const splitBig = splitPatchForNativeDiff(bigPatch, 160)
assert(splitBig.length === 3, `expected 3 chunks for 350-line diff, got ${splitBig.length}`)
for (const chunk of splitBig) {
  assert(chunk.split('\n').length <= 160, `chunk exceeded 160 rows: ${chunk.split('\n').length}`)
  assert(patchHasHunks(chunk), 'every chunk has a valid hunk header')
}
assert(splitBig[0]!.startsWith('@@ -10,'), `first chunk keeps starting line: ${splitBig[0]!.slice(0, 30)}`)
assert(splitBig[1]!.includes('+169,'), `second chunk advances new line number: ${splitBig[1]!.slice(0, 30)}`)

const formatPatchBody = Array.from({ length: 165 }, (_, idx) => ` line ${idx}`)
const formatPatch = [
  'From deadbeef Mon Sep 17 00:00:00 2001',
  '--- a/demo.ts',
  '+++ b/demo.ts',
  `@@ -1,${formatPatchBody.length} +1,${formatPatchBody.length} @@`,
  ...formatPatchBody,
  '-- ',
  '2.45.0',
].join('\n')
const splitFormatPatch = splitPatchForNativeDiff(formatPatch, 160)
assert(
  !splitFormatPatch.some((chunk) => chunk.includes('\n-- ')),
  `format-patch signature trailer must not become a diff deletion: ${JSON.stringify(splitFormatPatch.at(-1))}`,
)

assert(
  CODE_SPLIT_DIFF_MIN_WINDOW_WIDTH >= 1400,
  'split diff window threshold accounts for sidebar chrome',
)
assert(resolveCodeDiffLayout('auto', false) === 'stacked', 'auto diff stays stacked when detail pane is narrow')
assert(resolveCodeDiffLayout('auto', true) === 'split', 'auto diff uses side-by-side on wide windows')
assert(resolveCodeDiffLayout('stacked', true) === 'stacked', 'explicit stacked layout stays stacked on wide windows')
assert(resolveCodeDiffLayout('split', false) === 'split', 'explicit split layout stays split')

console.log('DIFF_PATCH_PASS')

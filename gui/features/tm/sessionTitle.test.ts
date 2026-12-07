// Behavior tests for the session-title hygiene helpers.
// The chrome title path (titleForSession in store.tsx) and the sidebar both
// depend on these to filter out placeholder-only titles from real ones — a
// regression here means a "···" or whitespace-only daemon title slips into
// the sidebar as a real-looking row.
// Run: bun features/tm/sessionTitle.test.ts

import { cleanSessionLabel, isMeaningfulSessionTitle, sessionSlugFromTitle } from './sessionTitle'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

// cleanSessionLabel: nullish/empty round-trips to ''
check('null → empty', cleanSessionLabel(null) === '')
check('undefined → empty', cleanSessionLabel(undefined) === '')
check('whitespace-only → empty', cleanSessionLabel('   \t\n  ') === '')

// cleanSessionLabel: collapses whitespace, strips invisible chars + bullet markers
check(
  'collapses internal whitespace',
  cleanSessionLabel('Fix\t  the    bug') === 'Fix the bug',
  cleanSessionLabel('Fix\t  the    bug')
)
check(
  'strips zero-width joiner',
  cleanSessionLabel('hello​ world') === 'hello world',
  cleanSessionLabel('hello​ world')
)
check(
  'strips BOM',
  cleanSessionLabel('﻿session') === 'session',
  cleanSessionLabel('﻿session')
)
check(
  'strips leading bullet/marker',
  cleanSessionLabel('● active session') === 'active session',
  cleanSessionLabel('● active session')
)
check(
  'preserves a real internal bullet',
  cleanSessionLabel('agent · session') === 'agent · session',
  cleanSessionLabel('agent · session')
)

// isMeaningfulSessionTitle: rejects placeholders, accepts real prose
check('rejects null', !isMeaningfulSessionTitle(null))
check('rejects empty', !isMeaningfulSessionTitle(''))
check('rejects whitespace', !isMeaningfulSessionTitle('   '))
check('rejects all dots', !isMeaningfulSessionTitle('...'))
check('rejects ellipsis', !isMeaningfulSessionTitle('…'))
check('rejects dashes', !isMeaningfulSessionTitle('— — —'))
check('rejects markers-only', !isMeaningfulSessionTitle('* · | ┃'))
check('accepts real title', isMeaningfulSessionTitle('Fix the login bug'))
check('accepts title with trailing ellipsis', isMeaningfulSessionTitle('Adding the new screen…'))
check('accepts harness name', isMeaningfulSessionTitle('Claude 10050'))
// the chrome-title path strips invisible chars before checking — a title that's
// invisible-only must read as a placeholder, not as real prose.
check('invisible-only rejected after cleaning', !isMeaningfulSessionTitle('​​'))

check(
  'slug normalizes CI RCA title',
  sessionSlugFromTitle('CI RCA + sootsim report-issue parser') === 'ci-rca-sootsim-report-issue',
  sessionSlugFromTitle('CI RCA + sootsim report-issue parser')
)
check('slug rejects one word', sessionSlugFromTitle('single') === undefined)
check(
  'slug caps to 34 chars',
  sessionSlugFromTitle('Investigating extremely verbose summarizer generated title labels') ===
    'investigating-extremely-verbose',
  sessionSlugFromTitle('Investigating extremely verbose summarizer generated title labels')
)

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('sessionTitle.test passed')

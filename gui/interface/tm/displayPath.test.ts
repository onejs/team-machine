// Behavior tests for displayPath.
// The path-tildification rule is small but used in every project picker row +
// every session-card subtitle — a regression that shows the full absolute path
// is immediately visible to the user.
// Run: bun interface/tm/displayPath.test.ts

import { displayPath } from './displayPath'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

// nullish / empty round-trip to ''
check('null → empty', displayPath(null) === '')
check('undefined → empty', displayPath(undefined) === '')
check('empty → empty', displayPath('') === '')

// macOS home tildifies
check('macOS home root → ~', displayPath('/Users/alex') === '~')
check('macOS home subpath → ~/sub', displayPath('/Users/alex/team-machine') === '~/team-machine')
check('macOS deep subpath → ~/a/b/c', displayPath('/Users/alex/a/b/c') === '~/a/b/c')

// Linux home tildifies
check('linux home root → ~', displayPath('/home/alex') === '~')
check('linux home subpath → ~/foo', displayPath('/home/alex/foo') === '~/foo')

// root user (both layouts)
check('linux root → ~', displayPath('/root') === '~')
check('macOS root → ~', displayPath('/var/root') === '~')

// already-tildified paths pass through unchanged
check('~ passes through', displayPath('~') === '~')
check('~/path passes through', displayPath('~/projects/foo') === '~/projects/foo')

// non-home absolute paths pass through unchanged (no false tildification)
check('/tmp passes through', displayPath('/tmp/foo') === '/tmp/foo')
check('/etc passes through', displayPath('/etc/hosts') === '/etc/hosts')
// the regex is intentionally strict on the home prefix — it must be /Users/<user>
// or /home/<user>, not /UsersWhatever or /home (no user segment).
check('/Users alone is not a home', displayPath('/Users') === '/Users')
check('/home alone is not a home', displayPath('/home') === '/home')
check('/Usersfoo passes through', displayPath('/Usersfoo') === '/Usersfoo')
check('relative path passes through', displayPath('src/main.rs') === 'src/main.rs')

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('displayPath.test passed')

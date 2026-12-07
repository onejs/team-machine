// Behavior tests for closing the current mobile chat: it must yield to the
// previously visited chat, not drop to the coordinator default.
// Run: bun interface/tm/mobile/mobileChatHistory.test.ts

import {
  chatHistoryBackPast,
  recordChatVisit,
} from './mobileChatHistory'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

// visit A -> B -> C, then close each in turn: yields B, then A, then nothing.
recordChatVisit('sA')
recordChatVisit('sB')
recordChatVisit('sC')
check('close C yields B', chatHistoryBackPast('sC') === 'sB')
check('close B yields A', chatHistoryBackPast('sB') === 'sA')
check('close A yields nothing (coordinator default takes over)', chatHistoryBackPast('sA') === undefined)

// a close for an id that isn't the stack top leaves the stack untouched.
recordChatVisit('sX')
recordChatVisit('sY')
check(
  'close of non-top id yields nothing',
  chatHistoryBackPast('sX') === undefined,
)
check('stack untouched: close of top still yields previous', chatHistoryBackPast('sY') === 'sX')
check('empty id yields nothing', chatHistoryBackPast('') === undefined)

if (failures > 0) {
  console.error(`mobileChatHistory: ${failures} failure(s)`)
  process.exit(1)
}
console.log('mobileChatHistory.test passed')

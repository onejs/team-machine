// one conversation with every row kind the phone's chat draws. the phone chat
// guard (scripts/test-phone-chat.ts) builds its rows and animates them.
const t0 = 1780579000000
const at = <const Item extends { kind: string; title: string }>(seq: number, item: Item) => ({
  id: `phone-${seq}`,
  seq,
  tsMs: t0 + seq * 1000,
  ...item,
})

const launchBrief = [
  '[team-machine] You were launched by session `p333197` to do the work below. This is your assignment: start on it now rather than waiting for further confirmation.',
  '',
  'You own one whole piece of the cleanup lane. Claim and read task t-1, then rebuild the settings screen so every row keeps its native control.',
  'Keep the iPhone identical, record each shared file you touched and why the phone is unchanged, and land it on main with before and after captures.',
  '',
  'This launch claims the task for your session. Link commits and mark the task done when complete. Message your launcher only when you are stopped and cannot do any useful work until it decides; a result, a plan or a finished step is not a blocker.',
  '',
  '[team-machine] For a finite assignment, after recording the task result, run `tm finish -m "<your concise result>"` as a shell command in this session.',
].join('\n')

const spawnedBrief = 'Spawned by session `b117246`: you are assigned Team Machine task t-2: Bring the phone chat rows back to their morning shape and prove the open and close motion on the simulator.'

const notification = (id: string, summary: string, status = 'completed') =>
  `<task-notification>\n<task-id>${id}</task-id>\n<status>${status}</status>\n<summary>${summary}</summary>\n</task-notification>`

const personLong = [
  'Here is what I want from the next pass on the chat list:',
  'the person\'s message keeps its drawn bubble and opens and closes with the spring,',
  'command groups collapse with motion in a finished turn and while the agent is still running,',
  'and nothing jumps by a whole row in one frame when it opens.',
].join('\n')

export const PHONE_CHAT_SESSION_ID = 's-phone-chat'
export const PHONE_CHAT_TAIL_ID = 's-phone-chat-tail'
export const PHONE_CHAT_LIVE_ID = 's-phone-chat-live'
export const PHONE_CHAT_STRESS_ID = 's-phone-chat-stress'
export const PHONE_CHAT_STRESS_REPLY_SEQ = 10_000
export const phoneChatStressStream: { publish?: (text: string) => void } = {}
export const PHONE_CHAT_DRAFT = {
  text: 'The checks are still running and I am writing up the first result.',
  tsMs: t0 + 25_000,
  seq: 25,
}

export const PHONE_CHAT_FLEET = at(25, {
  id: 'phone-fleet',
  kind: 'tool',
  title: 'exec_command',
  body: JSON.stringify({
    cmd: 'tm send fixture-review "Check the continued motion in this row while the message folds back into its header."',
  }),
  status: 'done',
})

export const PHONE_CHAT_ACTIVITY = [
  at(1, { kind: 'user', title: 'user', body: launchBrief, status: 'done' }),
  at(2, { kind: 'tool', title: 'Bash', body: JSON.stringify({ command: 'ls gui/interface/tm/mobile' }), status: 'done' }),
  at(3, { kind: 'tool', title: 'Bash', body: JSON.stringify({ command: 'git status --short' }), status: 'done' }),
  at(4, { kind: 'user', title: 'user', body: notification('b0no2d17u', 'Background command "Start the server" completed (exit code 0)') }),
  at(5, { kind: 'tool', title: 'Read', body: JSON.stringify({ file_path: 'gui/interface/tm/mobile/SessionFeed.tsx' }), status: 'done' }),
  { ...at(6, { kind: 'user', title: 'user', body: '[tm wait] job w-1 finished clean in 1h00m.\nRead output with `tm wait w-1`.' }), id: 'wait-wake:w-1' },
  at(7, { kind: 'assistant', title: 'assistant', body: 'Done with the first part. The settings rows keep their native switches.' }),
  at(8, { kind: 'user', title: 'user', body: '[team-machine] Worker x cannot continue because its provider account hit a hard limit.', sender: { kind: 'system', component: 'daemon' } }),
  { ...at(9, { kind: 'user', title: 'user', body: '[team-machine] wake: the build you were waiting on finished.' }), id: 'wake:build-1' },
  at(10, { kind: 'user', title: 'user', body: '[team-machine] agent mail from fable-platform-lead (r388310)\nPlease keep the phone rows identical while you work.\n[team-machine] end agent mail' }),
  at(11, { kind: 'user', title: 'user', body: 'The review found one clipped title on the Mac sidebar.', sender: { kind: 'principal', actor_kind: 'agent_session', id: 'b117879' } }),
  at(12, { kind: 'user', title: 'user', body: spawnedBrief, status: 'done' }),
  at(13, { kind: 'user', title: 'user', body: personLong, status: 'done' }),
  at(14, { kind: 'tool', title: 'Bash', body: JSON.stringify({ command: 'bun test' }), status: 'failed' }),
  at(15, { kind: 'user', title: 'user', body: notification('b1x9', 'Background command "Run the checks" failed with exit code 1', 'failed') }),
  at(16, { kind: 'assistant', title: 'assistant', body: 'The checks fail on one stale snapshot; fixing it next.' }),
  at(17, { kind: 'user', title: 'user', body: 'Retry that send please.', status: 'failed', statusDetail: 'The daemon is unreachable.' }),
  at(18, { kind: 'user', title: 'user', body: 'Go ahead and land it.', status: 'done' }),
  at(19, { kind: 'tool', title: 'Bash', body: JSON.stringify({ command: 'bun run typecheck' }), status: 'done' }),
  at(20, { kind: 'user', title: 'user', body: notification('b2k7', 'Background command "Watch the build" completed (exit code 0)') }),
  at(21, { kind: 'tool', title: 'Edit', body: JSON.stringify({ file_path: 'gui/interface/tm/mobile/SettingsScreen.tsx' }), status: 'done' }),
  at(22, { kind: 'tool', title: 'Bash', body: JSON.stringify({ command: 'git push origin HEAD:main' }), status: 'running' }),
  at(23, { kind: 'user', title: 'user', body: 'Also check the Mac toolbar.', status: 'sending' }),
  at(24, { kind: 'user', title: 'user', body: 'And then the web sidebar.', status: 'queued' }),
]

import { router, type VirtualListHandle, useWindowSize } from 'one'
import { useLayoutEffect, useRef, useState } from 'react'
import { TeamMachineProvider } from '../features/tm/store'
import type { ActivityItem } from '../features/tm/types'
import { notifySessionSend } from '../features/tm/useTeamMachineActions'
import { SessionFeed } from '../interface/tm/mobile/SessionFeed'
import { openFocusedChat } from '../interface/tm/mobile/next/openFocusedChat'
import { PHONE_CHAT_SESSION_ID, PHONE_CHAT_STRESS_ID, phoneChatStressStream } from '../interface/tm/mobile/phoneChatFixture'
import { FIXTURE_COMMANDS, FIXTURE_EPOCH, FIXTURE_OPENED_MS, FIXTURE_VIEWPORT, LAST_MESSAGE, readChatFrame, settledAtEnd } from './phoneChat.frames'

const FIRST_MESSAGE = 97
const PAGE_SIZE = 32

const epoch = FIXTURE_EPOCH
const line = 'The worker sent a progress update and the remaining checks are still running.'

function message(seq: number): ActivityItem {
  return {
    id: `stress-${seq}`,
    seq,
    tsMs: epoch + seq * 1000,
    kind: seq % 4 === 0 ? 'user' : 'assistant',
    title: `Message ${seq}`,
    body: [`Message ${seq}.`, ...Array.from({ length: seq % 5 }, () => line)].join(' '),
    status: 'done',
  }
}

const initial = Array.from({ length: LAST_MESSAGE - FIRST_MESSAGE + 1 }, (_, index) => message(FIRST_MESSAGE + index))
const commands: ActivityItem[] = FIXTURE_COMMANDS.map((cmd, index) => ({
  id: `stress-command-${index}`,
  seq: LAST_MESSAGE + index + 1,
  tsMs: epoch + (LAST_MESSAGE + index + 1) * 1000,
  kind: 'tool',
  title: 'exec_command',
  body: JSON.stringify({ cmd }),
  status: 'done',
}))

const ignoreAnswer = () => {}

function FeedFixture() {
  const { height } = useWindowSize()
  const [activity, setActivity] = useState(initial)
  const [active, setActive] = useState(true)
  const [entry, setEntry] = useState<'away' | 'loading' | 'ready'>('away')
  const [loadingOlder, setLoadingOlder] = useState(false)
  const requests = useRef(0)
  const pending = useRef<ReturnType<typeof Promise.withResolvers<boolean>> | undefined>(undefined)
  const list = useRef<VirtualListHandle | null>(null)

  function requestOlder() {
    if (pending.current) return
    const request = Promise.withResolvers<boolean>()
    pending.current = request
    requests.current++
    setLoadingOlder(true)
    void request.promise.then((alsoAppend) => {
      setActivity((previous) => {
        const first = previous[0]!.seq! - PAGE_SIZE
        const history = Array.from({ length: PAGE_SIZE }, (_, index) => message(first + index))
        return [...history, ...previous, ...(alsoAppend ? [message(previous.at(-1)!.seq! + 1)] : [])]
      })
      pending.current = undefined
      setLoadingOlder(false)
    })
  }

  useLayoutEffect(() => {
    globalThis.phoneChatFixture = {
      act(action) {
        switch (action.type) {
          case 'enter':
            setActive(action.active ?? true)
            if (action.replaceSnapshot) {
              setEntry('loading')
              requestAnimationFrame(() => {
                setActivity([...initial, message(LAST_MESSAGE + 1)])
                setEntry('ready')
              })
            } else {
              if (action.withCommands) setActivity([...initial, ...commands])
              setEntry('ready')
            }
            break
          case 'leave':
            setEntry('away')
            break
          case 'open-chat':
            void openFocusedChat(PHONE_CHAT_SESSION_ID)
            break
          case 'back':
            router.back()
            break
          case 'seek':
            if (!list.current) throw new Error('The fixture list has not mounted')
            list.current.scrollTo({ y: action.offset, animated: false })
            break
          case 'page':
            if (!pending.current) throw new Error('History was never requested')
            pending.current.resolve(action.alsoAppend ?? false)
            break
          case 'insert-command':
            setActivity((items) => [
              ...items.slice(0, -1),
              { ...commands[0]!, seq: LAST_MESSAGE - 0.5, tsMs: FIXTURE_OPENED_MS + 250 },
              items.at(-1)!,
            ])
            break
          case 'append':
            setActivity((previous) => [...previous, message(previous.at(-1)!.seq! + 1)])
            break
          case 'send':
            // the composer announces a send before its optimistic row lands
            notifySessionSend(PHONE_CHAT_STRESS_ID)
            setActivity((previous) => [...previous, { ...message(previous.at(-1)!.seq! + 1), kind: 'user' }])
            break
          case 'catch-up':
            // the rows written while the chat was away sync in after its local window painted
            setActivity((previous) => [
              ...previous,
              ...[...commands, message(LAST_MESSAGE + commands.length + 1)].map((item, index) => ({ ...item, tsMs: FIXTURE_OPENED_MS - 400 + index * 100 })),
            ])
            break
          case 'stream':
            if (!phoneChatStressStream.publish) throw new Error('The fixture stream is disconnected')
            phoneChatStressStream.publish(action.text)
            break
        }
      },
      read: readChatFrame,
      requestedPages: () => requests.current,
      settledAtEnd,
    }
    return () => { delete globalThis.phoneChatFixture }
  }, [])

  return (
    <div
      data-testid={FIXTURE_VIEWPORT}
      data-entered={entry === 'ready' || undefined}
      style={{ display: 'flex', flexDirection: 'column', height, flexShrink: 0 }}
    >
      {entry !== 'away' && (
        <SessionFeed
          sessionId={PHONE_CHAT_STRESS_ID}
          activity={activity}
          active={active}
          animateOpening
          loaded={entry === 'ready'}
          topInset={0}
          composerHeight={66}
          awaiting={false}
          sessionLive
          sessionWorking={activity.at(-1)?.kind === 'tool'}
          onAnswer={ignoreAnswer}
          hasMore={activity[0]!.seq! > PAGE_SIZE}
          loadingOlder={loadingOlder}
          onLoadOlder={requestOlder}
          scrollViewRef={list}
        />
      )}
    </div>
  )
}

export default function PhoneChatFixtureRoute() {
  return (
    <TeamMachineProvider selectedSessionId={PHONE_CHAT_STRESS_ID}>
      <FeedFixture />
    </TeamMachineProvider>
  )
}

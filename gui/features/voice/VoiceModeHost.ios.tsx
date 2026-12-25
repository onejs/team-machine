import { useEffect, useEffectEvent, useRef, useState } from 'react'
import { VoiceCall } from '../../native/FluidSpeechHost/VoiceCall.swift'
import { useSessionMessages } from '~/features/session/useSession'
import { TeamMachineClient } from '~/features/tm/api'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { sessionStatus } from '~/features/tm/sessionView'
import { useTeamMachineCommands, useTeamMachineConnectionValue, useTeamMachineRosterSession } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { showFeedback } from '~/interface/platform/toastFeedback'
import { deliverReply } from '~/interface/tm/replyDelivery'
import { sessionDisplaySlug } from '~/interface/tm/workspaceModel'
import { stopVoiceMode, updateVoiceMode, useVoiceMode, type VoiceService } from './voiceMode'

// the agent learns the mode from the messages themselves: the first explains the mark
// every spoken one carries, and a typed message needs no notice that voice is off.
const VOICE_MARK = '(voice)'
const VOICE_NOTE = `${VOICE_MARK} means I said this out loud and a voice will tell me the point of the last message in your turn. Work as usual, but end a turn like that with a short spoken answer: one to three plain sentences, the main point first, no Markdown, code, file paths, ids or lists. If you need a decision, ask one question. My words are transcribed, so expect small mistakes and ask if one matters.`

// a turn's last message and the end of the turn sync separately, in either order
const SETTLE_MS = 700
const CONTEXT_MESSAGES = 8
const CONTEXT_CHARS = 700

type FromMac =
  | { type: 'ready' }
  | { type: 'request'; text: string }
  | { type: 'transcript'; who: 'user' | 'voice'; text: string }
  | { type: 'error'; message: string }
  | { type: 'ended'; reason: 'quiet' | 'closed' }

export function VoiceModeHost() {
  const voice = useVoiceMode()
  const session = useTeamMachineRosterSession(voice?.sessionId)
  if (!voice || !session) return null
  return <Conversation key={`${voice.sessionId}:${voice.service}`} session={session} service={voice.service} />
}

function Conversation({ session, service }: { session: SessionRow; service: VoiceService }) {
  const sessionId = session.id
  const connection = useTeamMachineConnectionValue()
  const commands = useTeamMachineCommands()
  const { rows, result } = useSessionMessages(sessionId, 30)
  const working = sessionStatus(session) === 'working'
  const [connected, setConnected] = useState(false)
  // replies up to here were already in the chat, or have been told
  const told = useRef(Infinity)
  const briefed = useRef(false)

  const tell = (text: string, final: boolean) => void VoiceCall.send(JSON.stringify({ type: 'agent', text, final }))

  const receive = useEffectEvent(async (message: FromMac) => {
    switch (message.type) {
      case 'ready':
        updateVoiceMode({ phase: 'listening' })
        setConnected(true)
        break
      case 'request':
        updateVoiceMode({ phase: 'working' })
        try {
          await deliverReply(commands, sessionId, briefed.current ? `${message.text} ${VOICE_MARK}` : `${message.text}\n\n${VOICE_NOTE}`)
          briefed.current = true
        } catch (error) {
          updateVoiceMode({ phase: 'listening' })
          tell(`That did not reach the agent: ${error instanceof Error ? error.message : String(error)}`, true)
        }
        break
      case 'error':
        showFeedback(message.message, { durationMs: 7000 })
        stopVoiceMode()
        break
      case 'ended':
        showFeedback(message.reason === 'quiet' ? 'Voice mode turned off after a quiet spell' : 'Voice mode ended')
        stopVoiceMode()
    }
  })

  const reply = rows.find((row) => row.kind === 'message' && row.title === 'assistant' && row.body)
  const loaded = result.type === 'complete'
  const open = useEffectEvent(async () => {
    told.current = reply?.seq ?? 0
    const context = rows
      .filter((row) => row.kind === 'message' && row.body)
      .slice(0, CONTEXT_MESSAGES)
      .reverse()
      .map((row) => `${row.title === 'user' ? 'User' : 'Agent'}: ${row.body!.slice(0, CONTEXT_CHARS)}`)
      .join('\n\n')
    const client = new TeamMachineClient(
      { baseUrl: connection.url, token: connection.token ?? '', pin: connection.pin ?? '' },
      'daemon',
    )
    await VoiceCall.start(client.wsUrl('/ws/voice'), JSON.stringify({ type: 'start', service, agent: sessionDisplaySlug(session), context }))
  })
  useEffect(() => {
    if (!loaded) return
    const off = [
      VoiceCall.onMessage((text) => void receive(JSON.parse(text) as FromMac)),
      VoiceCall.onSpeaking((speaking) => updateVoiceMode({ speaking })),
      VoiceCall.onEnd((reason) => {
        recordDiagnosticEvent('voice.call_ended', { service, reason })
        if (stopVoiceMode()) showFeedback(reason ? `Voice mode stopped: ${reason}` : 'Voice mode ended')
      }),
    ]
    let live = true
    open().catch((error: unknown) => {
      recordDiagnosticEvent('voice.call_failed', { service, error: String(error) })
      if (!live) return
      showFeedback(error instanceof Error ? error.message : String(error), { durationMs: 7000 })
      stopVoiceMode()
    })
    return () => {
      live = false
      off.forEach((remove) => remove())
      void VoiceCall.stop()
    }
  }, [loaded, service])

  const sayReply = useEffectEvent((seq: number, body: string, final: boolean) => {
    if (seq <= told.current) return
    // progress stays untold, so the turn's end still speaks its last message
    if (final) {
      told.current = seq
      updateVoiceMode({ phase: 'listening' })
    }
    tell(body, final)
  })
  const replySeq = reply?.seq
  const replyBody = reply?.body
  useEffect(() => {
    if (!connected || replySeq === undefined || !replyBody) return
    const timer = setTimeout(() => sayReply(replySeq, replyBody, !working), SETTLE_MS)
    return () => clearTimeout(timer)
  }, [connected, replySeq, replyBody, working])

  const question = session.pending_question
  const ask = useEffectEvent((prompt: string, choices: string) =>
    tell(`The agent is waiting on a question: ${prompt}${choices ? ` The choices are: ${choices}.` : ''} It is answered by tapping in the chat.`, true))
  useEffect(() => {
    if (!connected || !question) return
    ask(question.prompt, (question.options ?? []).map(({ label }) => label).join(', '))
  }, [connected, question?.request_id])

  return null
}

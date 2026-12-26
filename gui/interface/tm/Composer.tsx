import { style } from 'one'
import { memo, use, type ReactNode } from 'react'
import { RefreshCw } from '~/interface/icons/lucide'
import { sessionStatus } from '~/features/tm/sessionView'
import { column } from '~/interface/layout'
import { ComposerAttachmentMenu } from './ComposerAttachmentMenu'
import { RecentSharesRow } from './mobile/RecentSharesRow'
import { ComposerAttachmentStrip } from './ComposerAttachments'
import {
  ComposerSendButton,
  ComposerSurface,
  ComposerTerminalButton,
  ComposerVoiceButton,
  useComposerFiles,
} from './ComposerChrome'
import { ComposerModelChip } from './ComposerModelChip'
import { ComposerSlashCommands } from './ComposerSlashCommands'
import {
  attachmentStrip,
  composerError,
  composerField,
  composerInlineActions,
  composerLeadingActions,
  ComposerMetaButton,
  composerSendActions,
  composerTrailingActions,
  ComposerTextArea,
} from './composerParts'
import { COMPOSER_LINE_HEIGHT, COMPOSER_TEXT_INSET, CONVERSATION_GUTTER, CONVERSATION_MAX_WIDTH } from './style'
import { useComposer, type ComposerButton, type ComposerModel, type ComposerProps } from './useComposer'
import { ChatBoardOpener } from './workspace/splitState'

export const composerColumn = style(column, {
  width: '100%', maxWidth: CONVERSATION_MAX_WIDTH + CONVERSATION_GUTTER * 2, alignSelf: 'center',
})
export const Composer = memo(function Composer({ instanceKey, ...props }: ComposerProps & { instanceKey?: string }) {
  return (
    <div {...composerColumn}>
      <ComposerSurface>
        <ComposerContents key={instanceKey} {...props} />
      </ComposerSurface>
    </div>
  )
})

function ComposerContents(props: ComposerProps) {
  const { session } = props
  const openBoard = use(ChatBoardOpener)
  const composer = useComposer(props)
  const { attachments, attachment, commands } = composer
  useComposerFiles(attachment.addFiles)
  return (
    <ComposerFrame
      composer={composer}
      above={
        <>
          {attachments.length ? (
            <div {...attachmentStrip}>
              <ComposerAttachmentStrip attachments={attachments} onRemove={attachment.remove} />
            </div>
          ) : null}
          <ComposerSlashCommands matches={commands.matches} selected={commands.selected} inset={COMPOSER_TEXT_INSET} onSelect={commands.complete} />
        </>
      }
      leading={
        <>
          <ComposerAttachmentMenu composer={composer} />
          {session ? <ComposerTerminalButton session={session} /> : null}
          {session ? <RecentSharesRow sessionId={session.id} working={sessionStatus(session) === 'working'} inline onOpenBoard={openBoard} /> : null}
          {composer.resume ? <ComposerMetaButton icon={RefreshCw} label="Resume" onPress={composer.resume} /> : null}
        </>
      }
      model={session ? <ComposerModelChip session={session} onError={composer.setControlError} /> : null}
    />
  )
}

// the one composer body: text over a single control row, choices leading and the
// model beside send. a chat and a new chat fill the same slots.
export function ComposerFrame({ composer, above, fields, leading, model, error = composer.error, send = composer.send, below, minLines = 1 }: {
  composer: ComposerModel
  above?: ReactNode
  fields?: ReactNode
  leading: ReactNode
  model: ReactNode
  error?: string
  send?: ComposerButton
  below?: ReactNode
  minLines?: number
}) {
  const { stop, voice } = composer
  return (
    <>
      {above}
      <div {...composerField}>
        <ComposerTextArea composer={composer} style={minLines > 1 ? { minHeight: COMPOSER_LINE_HEIGHT * minLines } : undefined} />
      </div>
      {fields}
      <div {...composerInlineActions}>
        <div {...composerLeadingActions}>{leading}</div>
        <div {...composerTrailingActions}>
          {/* the row keeps only the model chip, beside send */}
          {model}
          {error ? <span {...composerError} role="status">{error}</span> : null}
          {composer.retry && <ComposerMetaButton icon={RefreshCw} label="Retry" onPress={composer.retry} />}
          <div {...composerSendActions}>
            <ComposerVoiceButton voice={voice} />
            {stop && <ComposerSendButton action={stop} />}
            {(!stop || send.enabled) && <ComposerSendButton action={send} />}
          </div>
        </div>
      </div>
      {below}
    </>
  )
}

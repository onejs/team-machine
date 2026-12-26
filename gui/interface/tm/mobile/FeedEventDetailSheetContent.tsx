import { One, style, useIsFocused } from 'one'
import * as UI from 'one/ui'
import { lazy, memo, Suspense, useEffect } from 'react'
import { column, row, textSize } from '~/interface/layout'
import { Dialog, DialogSurface } from '~/ui/Dialog'
import { useTeamMachineCommands } from '~/features/tm/store'
import { useShadowScheme } from '../style'
import { openSessionMention } from '../openSessionMention'
import { WorkspaceFileDetail } from '../WorkspaceFileDetail'
import { AssistantMarkdown } from './ChatMarkdown'
import { showMiniToast } from './MiniToast'
import {
  closeFeedEventDetail,
  feedEventDetailCopyText, feedEventDetailSections,
  feedEventDetailTitle,
  useFeedEventDetail,
} from './feedEventDetail'
import { useSessionFile } from './useSessionChangedFiles'
import { toolStatus, useToolOutput } from './useToolOutput'

const TaskDialogDetail = lazy(() =>
  import('~/screens/tabs/TasksTab').then((m) => ({ default: m.TaskDialogDetail })),
)

const section = style(column, { gap: 6, minWidth: 0 })
const sectionLabel = style(textSize[2], {
  fontWeight: '600',
  color: 'var(--color9)',
})
const metaRow = style(row, { alignItems: 'center', flexWrap: 'wrap', gap: 8 })
const recipientChip = style(row, {
  alignItems: 'center',
  padding: '3px 10px',
  borderRadius: 999,
  backgroundColor: { default: 'var(--accent3)', hover: 'var(--accent4)', active: 'var(--accent4)' },
})
const recipientChipLabel = style(textSize[2], { fontWeight: '600', color: 'var(--accent11)' })
const badge = style(row, {
  alignItems: 'center',
  padding: '3px 9px',
  borderRadius: 999,
  backgroundColor: 'var(--color3)',
})
const badgeError = style(badge, { backgroundColor: 'var(--red3)' })
const badgeLabel = style(textSize[2], { fontWeight: '600', color: 'var(--color11)' })
const badgeErrorLabel = style(textSize[2], { fontWeight: '600', color: 'var(--red11)' })
const markdownCard = style(column, {
  borderRadius: 12,
  backgroundColor: 'var(--color2)',
  padding: '10px 14px',
  minWidth: 0,
})
const filePane = style(column, { height: 'min(55vh, 430px)', minWidth: 0 })
// what a tapped feed row holds, in the shared dialog: a task in its large size,
// anything else in a card with Copy
export const FeedEventDetailSheet = memo(function FeedEventDetailSheet() {
  const detail = useFeedEventDetail()
  const focused = useIsFocused()
  const scheme = useShadowScheme()
  const { file, source, loadingDiff, image } = useSessionFile(detail?.sessionId, detail?.filePath, { readOnly: detail?.fileReadOnly })
  const output = useToolOutput(detail)
  const commands = useTeamMachineCommands()
  const { refreshSessionGitActivity } = commands
  const sessionId = detail?.sessionId
  const filePath = detail?.filePath
  useEffect(() => {
    if (focused && sessionId && filePath) refreshSessionGitActivity(sessionId)
  }, [focused, sessionId, filePath, refreshSessionGitActivity])

  const open = focused && !!detail
  const onOpenChange = (next: boolean) => { if (!next) closeFeedEventDetail() }
  if (detail?.kind === 'task' && detail.taskId) {
    return (
      <DialogSurface open={open} onOpenChange={onOpenChange} size="large" label={detail.title}>
        <Suspense fallback={null}>
          <TaskDialogDetail
            key={detail.taskId}
            taskId={detail.taskId}
            onOpenSession={(id) => {
              closeFeedEventDetail()
              openSessionMention(id)
            }}
          />
        </Suspense>
      </DialogSurface>
    )
  }

  const isMessage = detail?.kind === 'message'
  const isError = detail?.status === 'error' || detail?.status === 'failed'
  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={feedEventDetailTitle(detail)}
      size={filePath ? 'large' : 'small'}
      width={560}
      leading={detail ? {
        label: 'Copy',
        onPress: () => {
          void One.Clipboard.setString(feedEventDetailCopyText(detail, file, source, output?.text))
          showMiniToast('Copied')
        },
      } : undefined}
    >
      {detail ? (
        <>
          {(detail.recipient || detail.model || detail.status) ? (
            <div {...metaRow}>
              {detail.recipient ? (
                detail.recipientSessionId ? (
                  <UI.Button
                    {...recipientChip}
                    onClick={() => {
                      const targetId = detail.recipientSessionId!
                      closeFeedEventDetail()
                      openSessionMention(targetId)
                    }}
                  >
                    <span {...recipientChipLabel}>{detail.recipient}</span>
                  </UI.Button>
                ) : (
                  <div {...badge}>
                    <span {...badgeLabel}>{detail.recipient}</span>
                  </div>
                )
              ) : null}
              {detail.model ? (
                <div {...badge}>
                  <span {...badgeLabel}>{detail.model}</span>
                </div>
              ) : null}
              {detail.status ? (
                <div {...(isError ? badgeError : badge)}>
                  <span {...(isError ? badgeErrorLabel : badgeLabel)}>{toolStatus(detail, output)}</span>
                </div>
              ) : null}
            </div>
          ) : null}

          {isMessage && detail.body ? (
            <section {...section} aria-label="Message">
              <span {...sectionLabel}>Message</span>
              <div {...markdownCard}>
                <AssistantMarkdown text={detail.body} sessionId={detail.sessionId} />
              </div>
            </section>
          ) : null}

          {filePath ? (
            <div {...filePane}>
              <WorkspaceFileDetail key={filePath} path={filePath} image={image} file={file} source={source} loadingDiff={loadingDiff} inlineDiff={detail.fileDiff} />
            </div>
          ) : null}

          {!filePath && detail.command && detail.command !== detail.body ? (
            <section {...section} aria-label={feedEventDetailSections(detail).command}>
              <span {...sectionLabel}>{feedEventDetailSections(detail).command}</span>
              {detail.kind === 'helper' ? (
                <div {...markdownCard}>
                  <AssistantMarkdown text={detail.command} sessionId={detail.sessionId} />
                </div>
              ) : (
                <UI.Code code={detail.command} language="bash" theme={scheme} />
              )}
            </section>
          ) : null}

          {output?.text ? (
            <section {...section} aria-label={feedEventDetailSections(detail).output}>
              <span {...sectionLabel}>{feedEventDetailSections(detail).output}</span>
              {detail.kind === 'helper' ? (
                <div {...markdownCard}>
                  <AssistantMarkdown text={output.text} sessionId={detail.sessionId} />
                </div>
              ) : (
                <UI.Code code={output.text} language="text" theme={scheme} />
              )}
            </section>
          ) : null}

          {detail.statusDetail && detail.statusDetail !== detail.status ? (
            <section {...section} aria-label="Details">
              <span {...sectionLabel}>Details</span>
              <UI.Code code={detail.statusDetail} language="text" theme={scheme} />
            </section>
          ) : null}
        </>
      ) : null}
    </Dialog>
  )
})

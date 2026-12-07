import { One, style, useIsFocused } from 'one'
import * as UI from 'one/ui'
import { memo, useEffect } from 'react'
import { Sheet } from '~/interface/Sheet'
import { column, row, singleLine, smallButton, textSize } from '~/interface/layout'
import { useTeamMachineCommands } from '~/features/tm/store'
import { useShadowScheme } from '../style'
import { openSessionMention } from '../openSessionMention'
import { WorkspaceFileDetail } from '../WorkspaceFileDetail'
import { AssistantMarkdown } from './ChatMarkdown'
import { showMiniToast } from './MiniToast'
import {
  closeFeedEventDetail,
  feedEventDetailCopyText,
  feedEventDetailTitle,
  useFeedEventDetail,
} from './feedEventDetail'
import { useSessionFile } from './useSessionChangedFiles'

const header = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 12 })
const fileHeader = style(header, { paddingInline: 16 })
const headerActions = style(row, { alignItems: 'center', gap: 8, flexShrink: 0 })
const title = style(textSize[6], singleLine, { fontWeight: '700', minWidth: 0, overflow: 'clip', flexShrink: 1 })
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
export const FeedEventDetailSheet = memo(function FeedEventDetailSheet() {
  const detail = useFeedEventDetail()
  const focused = useIsFocused()
  const scheme = useShadowScheme()
  const { file, source, loadingDiff, image } = useSessionFile(detail?.sessionId, detail?.filePath, { readOnly: detail?.fileReadOnly })
  const commands = useTeamMachineCommands()
  const { refreshSessionGitActivity } = commands
  const sessionId = detail?.sessionId
  const filePath = detail?.filePath
  useEffect(() => {
    if (focused && sessionId && filePath) refreshSessionGitActivity(sessionId)
  }, [focused, sessionId, filePath, refreshSessionGitActivity])

  const heading = feedEventDetailTitle(detail)
  const isMessage = detail?.kind === 'message'
  const isError = detail?.status === 'error' || detail?.status === 'failed'
  const copyPayload = detail ? feedEventDetailCopyText(detail, file, source) : ''

  return (
    <Sheet open={focused && !!detail} onOpenChange={(open) => { if (!open) closeFeedEventDetail() }}>
      {detail ? (
        <>
          <header {...(filePath ? fileHeader : header)}>
            <UI.Sheet.Title {...title}>{heading ?? ''}</UI.Sheet.Title>
            <div {...headerActions}>
              <UI.Button
                {...smallButton}
                onClick={() => {
                  void One.Clipboard.setString(copyPayload)
                  showMiniToast('Copied')
                }}
              >
                Copy
              </UI.Button>
              <UI.Button {...smallButton} onClick={closeFeedEventDetail}>Done</UI.Button>
            </div>
          </header>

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
                  <span {...(isError ? badgeErrorLabel : badgeLabel)}>{detail.status}</span>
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
            <section {...section} aria-label="Command">
              <span {...sectionLabel}>Command</span>
              <UI.Code
                code={detail.command}
                language="bash"
                theme={scheme}
              />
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
    </Sheet>
  )
})

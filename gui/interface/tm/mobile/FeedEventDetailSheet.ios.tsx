import { memo, useCallback, useEffect, useState } from 'react'
import { One, systemColor, useIsFocused, useSafeAreaInsets } from 'one'
import { iOS } from 'one/ios'
import { useTask } from '~/features/tasks/useTasks'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { NativeForm, NativeSection } from '~/ui/NativeChoice.ios'
import { NativeFormSheet } from '../NativeFormSheet.ios'
import { patchHasHunks } from '../diffPatch'
import { openSessionMention } from '../openSessionMention'
import { useStableCallback } from '../useStableCallback'
import { WorkspaceFileDetail } from '../WorkspaceFileDetail'
import { showMiniToast } from './MiniToast'
import {
  closeFeedEventDetail,
  feedEventDetailCopyText, feedEventDetailSections,
  feedEventDetailTitle,
  useFeedEventDetail,
  type FeedEventDetail,
} from './feedEventDetail'
import { TaskDetailView } from './next/BoardTasks.native'
import { WorktreeDiffList } from './next/CodeView.native'
import { useSessionFile } from './useSessionChangedFiles'
import { toolStatus, useToolOutput } from './useToolOutput'

const Swift = iOS
const MESSAGE_STYLE = { textStyle: 'body', textSelection: 'enabled', lineLimit: null } as const
const COMMAND_STYLE = { fontDesign: 'monospaced', textStyle: 'footnote', textSelection: 'enabled', lineLimit: null } as const
const DETAIL_STYLE = { fontDesign: 'monospaced', textStyle: 'caption', foregroundStyle: systemColor.secondaryLabel, textSelection: 'enabled', lineLimit: null } as const

export const FeedEventDetailSheet = memo(function FeedEventDetailSheet() {
  const detail = useFeedEventDetail()
  const open = useIsFocused() && !!detail
  const [presented, setPresented] = useState(open)
  if (open && !presented) setPresented(true)
  const onDismiss = useStableCallback(() => {
    if (!open) setPresented(false)
  })
  if (!presented) return null
  return <FeedEventDetailPresentation detail={detail} open={open} onDismiss={onDismiss} />
})

function FeedEventDetailPresentation({ detail, open, onDismiss }: {
  detail: FeedEventDetail | null
  open: boolean
  onDismiss: () => void
}) {
  const taskId = detail?.taskId
  const [taskTrail, setTaskTrail] = useState(() => taskId ? [taskId] : [])
  useEffect(() => {
    setTaskTrail((trail) => trail[0] === taskId ? trail : taskId ? [taskId] : [])
  }, [taskId])
  const activeTaskId = taskTrail.at(-1)
  const { task: activeTask } = useTask(activeTaskId)
  const openRelatedTask = useCallback((id: string) => {
    setTaskTrail((trail) => (trail.at(-1) === id ? trail : [...trail, id]))
  }, [])
  const popTask = useCallback(() => {
    setTaskTrail((trail) => (trail.length > 1 ? trail.slice(0, -1) : trail))
  }, [])
  const { file, source, loadingDiff, worktreeId, image } = useSessionFile(detail?.sessionId, detail?.filePath, { readOnly: detail?.fileReadOnly })
  const output = useToolOutput(detail)
  const connection = useTeamMachineConnectionValue()
  const insets = useSafeAreaInsets()
  const diff = file?.patch && worktreeId && patchHasHunks(file.patch) ? { file, worktreeId } : undefined
  const showingTask = Boolean(activeTask)
  const title = activeTask?.title || feedEventDetailTitle(detail)
  const isMessage = detail?.kind === 'message'
  const useLargeSheet = Boolean(
    showingTask
    || detail?.filePath
    || (isMessage && (detail?.body?.length ?? 0) > 160)
    || (detail?.command.length ?? 0) > 220
    || (detail?.statusDetail?.length ?? 0) > 180
    || (output?.text.length ?? 0) > 180
  )

  return (
    <NativeFormSheet
      open={open}
      onDismiss={onDismiss}
      onOpenChange={(next) => {
        if (!next) closeFeedEventDetail()
      }}
      title={title}
      size={useLargeSheet ? 'large' : 'form'}
      dismiss="done"
      onBack={taskTrail.length > 1 ? popTask : undefined}
      leading={detail && taskTrail.length <= 1 ? {
        label: 'Copy',
        systemImage: 'doc.on.doc',
        onPress: () => {
          const text = activeTask?.id ?? feedEventDetailCopyText(detail, file, source, output?.text)
          void One.Clipboard.setString(text)
          void One.Haptics.impact('soft')
          showMiniToast('Copied')
        },
      } : undefined}
    >
      {detail && activeTask ? (
        <TaskDetailView
          task={activeTask}
          onOpenTask={openRelatedTask}
          onLeaveCard={closeFeedEventDetail}
        />
      ) : detail && diff ? (
        <WorktreeDiffList
          files={[diff.file]}
          scope="working_tree"
          initialIndex={0}
          worktreeId={diff.worktreeId}
          refreshKey={0}
          connection={connection}
        />
      ) : detail?.filePath ? (
        <WorkspaceFileDetail key={detail.filePath} path={detail.filePath} image={image} file={file} source={source} loadingDiff={loadingDiff} inlineDiff={detail.fileDiff} bottomInset={insets.bottom + 18} />
      ) : detail ? (
        <NativeForm>
          {(detail.recipient || detail.model || detail.status) ? (
            <NativeSection>
              {detail.recipient ? (
                detail.recipientSessionId ? (
                  <Swift.Button
                    label={detail.recipient}
                    systemImage="bubble.left"
                    onPress={() => {
                      const targetId = detail.recipientSessionId!
                      closeFeedEventDetail()
                      openSessionMention(targetId)
                    }}
                  />
                ) : (
                  <Swift.LabeledContent label="Target" value={detail.recipient} />
                )
              ) : null}
              {detail.model ? <Swift.LabeledContent label="Model" value={detail.model} /> : null}
              {detail.status ? <Swift.LabeledContent label="Status" value={toolStatus(detail, output) ?? detail.status} /> : null}
            </NativeSection>
          ) : null}

          {isMessage && detail.body ? (
            <NativeSection title="Message">
              <Swift.Text text={detail.body} swiftStyle={MESSAGE_STYLE} />
            </NativeSection>
          ) : null}

          {detail.command && detail.command !== detail.body ? (
            <NativeSection title={feedEventDetailSections(detail).command}>
              <Swift.Text text={detail.command} swiftStyle={detail.kind === 'helper' ? MESSAGE_STYLE : COMMAND_STYLE} />
            </NativeSection>
          ) : null}

          {output?.text ? (
            <NativeSection title={feedEventDetailSections(detail).output}>
              <Swift.Text text={output.text} swiftStyle={detail.kind === 'helper' ? MESSAGE_STYLE : DETAIL_STYLE} />
            </NativeSection>
          ) : null}

          {detail.statusDetail && detail.statusDetail !== detail.status ? (
            <NativeSection title="Details">
              <Swift.Text text={detail.statusDetail} swiftStyle={DETAIL_STYLE} />
            </NativeSection>
          ) : null}
        </NativeForm>
      ) : null}
    </NativeFormSheet>
  )
}

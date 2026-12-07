import { PlaceholderLines } from '~/interface/Loader'
import { ChevronLeft, RefreshCw } from '~/interface/icons/lucide'
import { useRouter, style } from 'one'
import { memo, useCallback, useEffect, useMemo, useState } from 'react'
import { useSafeAreaInsets } from 'one'
import { TeamMachineClient } from '~/features/tm/api'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { ChangedFile } from '~/features/tm/types'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { fetchCommitDiff } from '~/features/workspace/commitDiff'
import { GlassIconButton } from '~/interface/tm/GlassIconButton'
import {
  MobileFileDiffEmpty,
  MobileFileDiffHeader,
  MobileFileDiffRows,
} from '~/interface/tm/MobileFileDiff'
import { MobileAnimatedHeader, mobileHeaderTotalHeight } from './MobileAnimatedHeader'
import { MobilePaneHeaderTitle } from './MobileHeaderTitleContent'
import { MOBILE_BACK_CARET_SIZE, MOBILE_BACK_CHIP_SIZE } from './mobileVisualTokens'
import { navigateBack } from './navBack'
import { column, fill, quietScroll, row, scrollY, singleLine, textSize } from '~/interface/layout'

const taskCommitScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const taskCommitScroll = style(scrollY, quietScroll)

const taskCommitLoading = style(column, {
  paddingTop: 20,
  paddingLeft: 20,
  paddingRight: 20,
  gap: 10,
})

const TASK_COMMIT_PLACEHOLDER_LINES = ['44%', '88%', '70%'] as const

const taskCommitEmpty = style(column, {
  height: 220,
  alignItems: 'center',
  justifyContent: 'center',
  paddingLeft: 28,
  paddingRight: 28,
  gap: 6,
})

const emptyTitle = style(textSize[4], {
  color: 'var(--color11)',
  fontWeight: '600',
  textAlign: 'center',
})

const emptyDetail = style(textSize[2], { color: 'var(--color9)', textAlign: 'center' })

const taskCommitDiff = style(column, { paddingTop: 8, paddingBottom: 8 })

const fileDiff = style(column, { paddingTop: 6, paddingBottom: 6 })

const taskCommitError = style(column, { padding: '10px 14px' })

const errorLabel = style(textSize[2], { color: 'var(--red11)', fontWeight: '500' })

const fileHeader = style(row, { alignItems: 'center', gap: 8, minWidth: 0 })

const filePathLabel = style(textSize[2], singleLine, { color: 'var(--color10)', paddingLeft: 44 })

const TITLE_HEIGHT = 66
const CONFORMANCE_COMMIT_FILES: ChangedFile[] = [{
  path: 'gui/features/tm/conformanceScenario.ts',
  status: 'modified',
  additions: 2,
  deletions: 1,
  diff: [
    { kind: 'hunk', text: '@@ -1,2 +1,3 @@' },
    { kind: 'del', text: '-mutable clock' },
    { kind: 'add', text: '+one fixed clock' },
    { kind: 'ctx', text: ' production component' },
  ],
}]

type LoadState =
  | { status: 'loading'; files: ChangedFile[]; subject?: string; repoRoot?: string }
  | { status: 'ready'; files: ChangedFile[]; subject: string; repoRoot: string }
  | { status: 'error'; files: ChangedFile[]; message: string; subject?: string; repoRoot?: string }

export const TaskCommitDiffScreen = memo(function TaskCommitDiffScreen({
  sha,
  projectId,
}: {
  sha: string
  projectId?: string
}) {
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const connection = useTeamMachineConnectionValue()
  const conformanceScenario = useConformanceScenario()
  const conformanceState = conformanceScenario?.drive?.scenarioState
  const [loadState, setLoadState] = useState<LoadState>(() => {
    if (conformanceState === 'task-commit-ready' || conformanceState === 'task-commit-retry-success') {
      return { status: 'ready', files: CONFORMANCE_COMMIT_FILES, subject: 'Deterministic conformance diff', repoRoot: '/fixtures/team-machine' }
    }
    if (conformanceState === 'task-commit-empty') {
      return { status: 'ready', files: [], subject: 'Empty deterministic commit', repoRoot: '/fixtures/team-machine' }
    }
    if (conformanceState === 'task-commit-error') {
      return { status: 'error', files: [], message: 'Deterministic commit diff failed' }
    }
    return { status: 'loading', files: [] }
  })
  const headerHeight = mobileHeaderTotalHeight({
    topInset: insets.top + 6,
    titleHeight: TITLE_HEIGHT,
    subHeaderHeight: 0,
    subHeaderGap: 0,
    contentGap: 8,
  })
  const client = useMemo(
    () =>
      new TeamMachineClient({
        baseUrl: connection.url,
        token: connection.token,
        pin: connection.pin,
      }),
    [connection.pin, connection.token, connection.url]
  )

  const loadDiff = useCallback(async () => {
    if (conformanceState?.startsWith('task-commit-')) {
      setLoadState({
        status: 'ready',
        files: CONFORMANCE_COMMIT_FILES,
        subject: 'Deterministic conformance diff',
        repoRoot: '/fixtures/team-machine',
      })
      return
    }
    setLoadState((current) => ({
      status: 'loading',
      files: current.files,
      subject: current.subject,
      repoRoot: current.repoRoot,
    }))
    try {
      const diff = await fetchCommitDiff(client, sha, projectId)
      setLoadState({
        status: 'ready',
        files: diff.files,
        subject: diff.subject,
        repoRoot: diff.repo_root,
      })
    } catch (error) {
      // hoisted out of the updater: hermes lazy compilation can lose a catch
      // binding captured by a deferred setState closure (renders as a
      // ReferenceError crash behind the root error boundary).
      const message = error instanceof Error ? error.message : 'Could not load commit diff'
      setLoadState((current) => ({
        status: 'error',
        files: current.files,
        subject: current.subject,
        repoRoot: current.repoRoot,
        message,
      }))
    }
  }, [client, conformanceState, projectId, sha])

  useEffect(() => {
    if (conformanceState === 'task-commit-loading') {
      setLoadState({ status: 'loading', files: [] })
      return
    }
    if (conformanceState === 'task-commit-ready' || conformanceState === 'task-commit-retry-success') {
      setLoadState({ status: 'ready', files: CONFORMANCE_COMMIT_FILES, subject: 'Deterministic conformance diff', repoRoot: '/fixtures/team-machine' })
      return
    }
    if (conformanceState === 'task-commit-empty') {
      setLoadState({ status: 'ready', files: [], subject: 'Empty deterministic commit', repoRoot: '/fixtures/team-machine' })
      return
    }
    if (conformanceState === 'task-commit-error') {
      setLoadState({ status: 'error', files: [], message: 'Deterministic commit diff failed' })
      return
    }
    void loadDiff()
  }, [conformanceState, loadDiff])

  const projectName = repoLabel(loadState.repoRoot)

  return (
    <div {...taskCommitScreen} data-testid="task-commit-screen">
      <div {...taskCommitScroll}>
        <div {...column} style={{ paddingTop: headerHeight, paddingBottom: insets.bottom + 24 }}>
          {loadState.status === 'loading' && loadState.files.length === 0 ? (
            <div {...taskCommitLoading} data-testid="task-commit-loading" aria-label="Loading commit diff">
              <PlaceholderLines widths={TASK_COMMIT_PLACEHOLDER_LINES} height={11} gap={10} surfaceHeight={96} />
            </div>
          ) : loadState.files.length === 0 ? (
            <div {...taskCommitEmpty} data-testid="task-commit-empty">
              <span {...emptyTitle}>
                No changes
              </span>
              <span {...emptyDetail}>
                This commit does not carry a patch.
              </span>
            </div>
          ) : (
            <div {...taskCommitDiff} data-testid="task-commit-diff">
              {loadState.files.map((file) => (
                <div {...fileDiff} key={file.path}>
                  <MobileFileDiffHeader file={file} projectName={projectName} />
                  {file.diff.length ? (
                    <MobileFileDiffRows lines={file.diff} filePath={file.path} patch={file.patch} lineKeyPrefix={`${sha}:${file.path}:`} />
                  ) : (
                    <MobileFileDiffEmpty />
                  )}
                </div>
              ))}
            </div>
          )}
          {loadState.status === 'error' ? (
            <div {...taskCommitError} data-testid="task-commit-error">
              <span {...errorLabel}>
                {loadState.message}
              </span>
            </div>
          ) : null}
        </div>
      </div>

      <MobileAnimatedHeader
        collapsible={false}
        topInset={insets.top + 6}
        titleHeight={TITLE_HEIGHT}
        rowPaddingHorizontal={12}
        rowGap={10}
        subHeaderHeight={0}
        subHeaderGap={0}
        titleLeftContent={
          <div {...fileHeader}>
            <GlassIconButton
              label="Back"
              onPress={() => navigateBack(router)}
              size={MOBILE_BACK_CHIP_SIZE}
            >
              <ChevronLeft size={MOBILE_BACK_CARET_SIZE} color="color11" />
            </GlassIconButton>
            <MobilePaneHeaderTitle title={sha.slice(0, 10)} />
          </div>
        }
        titleSubtitleContent={
          loadState.subject ? (
            <span {...filePathLabel}>
              {loadState.subject}
            </span>
          ) : null
        }
        titleRightContent={
          <GlassIconButton
            testID="task-commit-retry"
            label="Refresh diff"
            onPress={loadDiff}
            size={MOBILE_BACK_CHIP_SIZE}
          >
            <RefreshCw size={MOBILE_BACK_CARET_SIZE} color="color11" />
          </GlassIconButton>
        }
      />
    </div>
  )
})

function repoLabel(repoRoot?: string) {
  const trimmed = repoRoot?.trim()
  if (!trimmed) return undefined
  const parts = trimmed.split('/').filter(Boolean)
  return parts[parts.length - 1]
}

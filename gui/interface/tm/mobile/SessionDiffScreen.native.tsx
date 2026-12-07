import { LoadingSurface, PlaceholderLines } from '~/interface/Loader'
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  FileDiff,
  GitCommitHorizontal,
  Earth,
  RefreshCw,
  Users,
} from '~/interface/icons/lucide'
import { One, Stack, type Href, useIsFocused, useRouter, style } from 'one'
import { memo, useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { Alert } from '~/interface/platform/alert'
import { useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import type { ApiSessionGitCommit, ApiSessionGitChanges } from '~/features/tm/api'
import { useSession, useSessions } from '~/features/session/useSession'
import { useTeamMachineCommands, useTeamMachineSessionGitChanges } from '~/features/tm/store'
import type { ChangedFile } from '~/features/tm/types'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useProjects } from '~/features/workspace/useWorkspace'
import { IS_ANDROID } from '~/features/tm/platform'
import { changeSetFilesToFiles } from '~/features/workspace/changeModel'
import { GlassIconButton } from '~/interface/tm/GlassIconButton'
import {
  MobileFileDiffEmpty,
  MobileFileDiffHeader,
  MobileFileDiffRows,
} from '~/interface/tm/MobileFileDiff'
import { sessionDisplaySlug } from '../workspaceModel'
import { MetaSeparator } from '../MetaSeparator'
import { MobileAnimatedHeader, mobileHeaderTotalHeight } from './MobileAnimatedHeader'
import { MobilePaneHeaderTitle } from './MobileHeaderTitleContent'
import { MOBILE_BACK_CARET_SIZE, MOBILE_BACK_CHIP_SIZE } from './mobileVisualTokens'
import { navigateBack } from './navBack'
import { useSessionPreview } from './useSessionPreview'
import { column, fill, lines, quietScroll, row, scrollY, singleLine, smallButton, textSize } from '~/interface/layout'

const sessionDiffScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const sessionDiffScroll = style(scrollY, quietScroll)

const sessionDiffScreenColumn = style(column, {
  paddingLeft: 16,
  paddingRight: 16,
  paddingTop: 10,
  paddingBottom: 18,
  gap: 10,
  borderWidth: 0,
  borderBottomWidth: 1,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
})

const sessionDiffScreenRow = style(row, { alignItems: 'center', gap: 10 })

const diffHeading = style(row, fill, { minWidth: 0, alignItems: 'center', gap: 8 })

const sessionDiffScreenText = style(textSize[5], { fontWeight: '600', color: 'var(--color12)' })

const diffDescription = style(textSize[3], { color: 'var(--color9)', lineHeight: '20px' })

const diffMetrics = style(row, { gap: 8 })

const sessionDiffError = style(textSize[2], { color: 'var(--red11)', fontWeight: '500' })

const sessionDiffContent = style(column, {
  borderWidth: 0,
  borderTopWidth: 1,
  borderBottomWidth: 1,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
})

const diffHeaderTitle = style(row, { alignItems: 'center', gap: 8, minWidth: 0 })

const diffHeaderSubtitle = style(textSize[2], singleLine, { color: 'var(--color10)', paddingLeft: 46 })

const sessionDiffScreenBox = style(column, {
  position: 'absolute',
  left: 0,
  right: 0,
  bottom: 0,
  paddingLeft: 12,
  paddingRight: 12,
  paddingTop: 30,
})

const diffActions = style(row, { gap: 10 })

const diffAction = style(smallButton, fill, {
  height: 48,
  padding: '0 var(--c-space-3-5)',
  borderRadius: 14,
  fontWeight: '600',
  color: 'var(--color)',
  backgroundColor: { default: 'var(--background)', active: 'var(--background-press)' },
  opacity: { default: 1, active: 0.7 },
})

const metricRow = style(row, {
  alignItems: 'center',
  gap: 5,
  paddingLeft: 10,
  paddingRight: 10,
  height: 30,
  borderRadius: 999,
  backgroundColor: 'var(--color3)',
})

const metricText = style(textSize[4], {
  fontSize: 11,
  lineHeight: '14px',
  fontWeight: '600',
  color: 'var(--color11)',
  fontVariant: 'tabular-nums',
})

const sectionTitleRow = style(row, {
  paddingLeft: 16,
  paddingRight: 16,
  paddingTop: 24,
  paddingBottom: 10,
  alignItems: 'center',
  gap: 8,
})

const sectionTitleText = style(textSize[3], { fontWeight: '600', color: 'var(--color12)' })

const sectionCount = style(textSize[2], {
  fontWeight: '600',
  color: 'var(--color9)',
  fontVariant: 'tabular-nums',
})

const commitCard = style(row, {
  minHeight: 74,
  alignItems: 'center',
  gap: 11,
  padding: '11px 16px',
  borderColor: 'var(--color4)',
  backgroundColor: { active: 'var(--color2)' },
  borderRightWidth: 0,
  borderBottomWidth: 0,
  borderLeftWidth: 0,
  borderStyle: 'solid',
})

const commitRowColumn = style(column, fill, { minWidth: 0, gap: 5 })

const commitSubject = style(textSize[3], lines[2], { fontWeight: '600', color: 'var(--color12)' })

const commitMetadata = style(row, { alignItems: 'center', gap: 6, flexWrap: 'wrap' })

const commitRowText = style(textSize[1], {
  fontFamily: 'ui-monospace, Menlo, monospace',
  fontWeight: '500',
  color: 'var(--color9)',
})

const commitAgeText = style(textSize[1], { fontWeight: '600', color: 'var(--color9)' })

const commitRowBox = style(column, {
  padding: '2px 7px',
  borderRadius: 999,
  backgroundColor: 'var(--color3)',
})

const commitSessionLabel = style(textSize[4], singleLine, {
  fontSize: 10,
  lineHeight: '13px',
  fontWeight: '700',
  color: 'var(--color10)',
})

const contributorSectionRow = style(row, {
  minHeight: 54,
  alignItems: 'center',
  gap: 9,
  paddingRight: 16,
  paddingTop: 10,
  paddingBottom: 10,
  backgroundColor: 'var(--color2)',
  borderWidth: 0,
  borderTopWidth: 1,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
})

const contributorSectionBox = style(column, { width: 7, height: 7, borderRadius: 999 })

const contributorSectionColumn = style(column, fill, { minWidth: 0, gap: 1 })

const contributorSectionText = style(textSize[3], singleLine, { fontWeight: '600', color: 'var(--color12)' })

const contributorDetail = style(textSize[1], { color: 'var(--color9)', fontWeight: '600' })

const contributorStats = style(row, { gap: 6 })

const contributorAdditions = style(textSize[1], { fontWeight: '600', color: 'var(--green9)' })

const contributorDeletions = style(textSize[1], { fontWeight: '600', color: 'var(--red9)' })

const contributorFile = style(column, {
  borderWidth: 0,
  borderTopWidth: 1,
  borderColor: 'var(--color4)',
  overflow: 'hidden',
  borderStyle: 'solid',
})

const emptySectionColumn = style(column, {
  minHeight: 130,
  alignItems: 'center',
  justifyContent: 'center',
  padding: '24px 30px',
  gap: 6,
  borderWidth: 0,
  borderTopWidth: 1,
  borderBottomWidth: 1,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
})

const emptySectionText = style(textSize[3], {
  color: 'var(--color11)',
  fontWeight: '600',
  textAlign: 'center',
})

const emptySectionDescription = style(textSize[2], {
  color: 'var(--color9)',
  textAlign: 'center',
  lineHeight: '18px',
})

const TITLE_HEIGHT = 66
const ACTION_BAR_HEIGHT = 106
const APPROVAL_TEXT = 'The user approved this session Git work, including its child agents.'

export const SessionDiffScreen = memo(function SessionDiffScreen({
  sessionId,
}: {
  sessionId: string
}) {
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const commands = useTeamMachineCommands()
  const { refreshSessionGitActivity } = commands
  const focused = useIsFocused()
  useEffect(() => {
    if (focused && sessionId) refreshSessionGitActivity(sessionId)
  }, [focused, sessionId, refreshSessionGitActivity])
  const sessionChanges = useTeamMachineSessionGitChanges()
  const { session } = useSession(sessionId)
  const sessions = useSessions()
  const projects = useProjects()
  const [collapsedFiles, setCollapsedFiles] = useState<Set<string>>(() => new Set())
  const { openPreview } = useSessionPreview(sessionId)
  const gitState = sessionChanges.sessionGitActivityBySession[sessionId]
  const activity = gitState?.activity
  const sessionById = useMemo(
    () => new Map(sessions.rows.map((row) => [row.id, row])),
    [sessions.rows]
  )
  const projectNameById = useMemo(
    () => new Map(projects.rows.map((project) => [project.project_id, project.name])),
    [projects.rows]
  )
  const contributorGroups = useMemo(
    () =>
      (activity?.sessions ?? []).map((contribution) => ({
        contribution,
        files: changeSetFilesToFiles(contribution.files),
        session: sessionById.get(contribution.session_id),
      })),
    [activity?.sessions, sessionById]
  )
  const childCount = Math.max(0, (activity?.sessions.length ?? 1) - 1)
  const headerHeight = mobileHeaderTotalHeight({
    topInset: insets.top + 6,
    titleHeight: TITLE_HEIGHT,
    subHeaderHeight: 0,
    subHeaderGap: 0,
    contentGap: 8,
  })

  const refreshGit = useCallback(() => {
    One.Haptics.selection()
    refreshSessionGitActivity(sessionId)
  }, [refreshSessionGitActivity, sessionId])
  const approveDiff = useCallback(() => {
    One.Haptics.impact('soft')
    commands.sendToSession(sessionId, APPROVAL_TEXT)
    Alert.alert('Approved', 'Sent approval to the agent.')
  }, [commands, sessionId])
  const openCommit = useCallback(
    (commit: ApiSessionGitCommit) => {
      One.Haptics.selection()
      const query = commit.project_id ? `?projectId=${encodeURIComponent(commit.project_id)}` : ''
      const href = One.platform === 'ios'
        ? `/session/${encodeURIComponent(sessionId)}/commit/${encodeURIComponent(commit.sha)}${query}`
        : `/tasks/commit/${encodeURIComponent(commit.sha)}${query}`
      router.push(href as Href)
    },
    [router, sessionId]
  )
  const toggleFile = useCallback((key: string) => {
    setCollapsedFiles((current) => {
      const next = new Set(current)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return next
    })
  }, [])

  return (
    <div {...sessionDiffScreen} data-testid="session-diff-screen">
      <div {...sessionDiffScroll}>
        <div {...column} style={{ paddingTop: headerHeight, paddingBottom: ACTION_BAR_HEIGHT + insets.bottom + 18 }}>
          <div {...sessionDiffScreenColumn}>
            <div {...sessionDiffScreenRow}>
              <div {...diffHeading}>
                <FileDiff size={18} color="color10" />
                <span {...sessionDiffScreenText}>
                  Session work
                </span>
              </div>
              {gitState?.status === 'loading' ? (
                <div
                  data-testid="session-diff-loading"
                  aria-label="Loading Git activity"
                  style={{ width: 40, height: 6, borderRadius: 3, overflow: 'hidden' }}
                >
                  <LoadingSurface style={{ width: '100%', height: '100%' }} />
                </div>
              ) : null}
            </div>
            <span {...diffDescription}>
              {childCount > 0
                ? `Changes from this session and ${childCount} child ${childCount === 1 ? 'agent' : 'agents'}, grouped by who did the work.`
                : 'Changes and commits attributed to this session.'}
            </span>
            <div {...diffMetrics}>
              <Metric icon={<FileDiff size={14} color="color10" />} value={activity?.file_count ?? 0} label="files" />
              <Metric icon={<GitCommitHorizontal size={14} color="color10" />} value={activity?.commits.length ?? 0} label="commits" />
              {childCount > 0 ? <Metric icon={<Users size={14} color="color10" />} value={childCount} label="children" /> : null}
            </div>
            {gitState?.status === 'error' ? (
              <span {...sessionDiffError} data-testid="session-diff-error">
                {gitState.message}
              </span>
            ) : null}
          </div>

          <SectionTitle title="Commits" count={activity?.commits.length ?? 0} />
          {activity?.commits.length ? (
            <div {...sessionDiffContent} data-testid="session-diff-content">
              {activity.commits.map((commit, index) => (
                <CommitRow
                  key={`${commit.project_id ?? 'project'}:${commit.sha}`}
                  commit={commit}
                  first={index === 0}
                  sessionById={sessionById}
                  rootSessionId={sessionId}
                  onPress={() => openCommit(commit)}
                />
              ))}
            </div>
          ) : (
            <EmptySection
              testID="session-diff-empty"
              loading={!activity && gitState?.status !== 'error'}
              title="No attributed commits"
              body="Commits appear here when Team Machine can tie them to this session or one of its children."
            />
          )}

          <SectionTitle title="Changes" count={activity?.file_count ?? 0} />
          {contributorGroups.some((group) => group.files.length > 0) ? (
            <div {...sessionDiffContent}>
              {contributorGroups.map(({ contribution, files, session: contributor }) =>
                files.length ? (
                  <ContributorSection
                    key={contribution.session_id}
                    contribution={contribution}
                    files={files}
                    session={contributor}
                    rootSessionId={sessionId}
                    projectName={contribution.project_id ? projectNameById.get(contribution.project_id) : undefined}
                    collapsedFiles={collapsedFiles}
                    onToggleFile={toggleFile}
                  />
                ) : null
              )}
            </div>
          ) : (
            <EmptySection
              loading={!activity && gitState?.status !== 'error'}
              title="No uncommitted changes"
              body="Files this session and its child sessions have left uncommitted appear here."
            />
          )}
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
          <div {...diffHeaderTitle}>
            <GlassIconButton testID="session-diff-back" label="Back" onPress={() => navigateBack(router)} size={MOBILE_BACK_CHIP_SIZE}>
              <ChevronLeft size={MOBILE_BACK_CARET_SIZE} color="color11" />
            </GlassIconButton>
            <MobilePaneHeaderTitle title="Git activity" />
          </div>
        }
        titleSubtitleContent={
          session ? (
            <span {...diffHeaderSubtitle}>
              {sessionDisplaySlug(session)}{childCount ? ` + ${childCount} ${childCount === 1 ? 'child' : 'children'}` : ''}
            </span>
          ) : null
        }
        titleRightContent={
          <GlassIconButton label="Refresh Git activity" onPress={refreshGit} size={MOBILE_BACK_CHIP_SIZE}>
            <RefreshCw size={MOBILE_BACK_CARET_SIZE} color="color11" />
          </GlassIconButton>
        }
      />

      {IS_ANDROID ? (
        <div {...sessionDiffScreenBox} style={{ paddingBottom: Math.max(insets.bottom, 10) }}>
          <div {...diffActions}>
            <UI.Button {...diffAction} data-theme="green" onClick={approveDiff}>
              <Check size={16} />
              Approve
            </UI.Button>
            <UI.Button {...diffAction} onClick={openPreview}>
              <Earth size={16} />
              Preview
            </UI.Button>
          </div>
        </div>
      ) : (
        <Stack.Toolbar>
          <Stack.Toolbar.Button onClick={openPreview}>
            Preview
          </Stack.Toolbar.Button>
          <Stack.Toolbar.Spacer />
          <Stack.Toolbar.Button variant="prominent" onClick={approveDiff}>
            Approve
          </Stack.Toolbar.Button>
        </Stack.Toolbar>
      )}
    </div>
  )
})

const Metric = memo(function Metric({
  icon,
  value,
  label,
}: {
  icon: ReactNode
  value: number
  label: string
}) {
  return (
    <div {...metricRow}>
      {icon}
      <span {...metricText}>
        {value} {label}
      </span>
    </div>
  )
})

const SectionTitle = memo(function SectionTitle({ title, count }: { title: string; count: number }) {
  return (
    <div {...sectionTitleRow}>
      <span {...sectionTitleText}>
        {title}
      </span>
      <span {...sectionCount}>
        {count}
      </span>
    </div>
  )
})

const CommitRow = memo(function CommitRow({
  commit,
  first,
  sessionById,
  rootSessionId,
  onPress,
}: {
  commit: ApiSessionGitCommit
  first: boolean
  sessionById: ReadonlyMap<string, SessionRow>
  rootSessionId: string
  onPress: () => void
}) {
  return (
    <UI.Button
      {...commitCard}
      onClick={onPress}
      aria-label={`Open commit ${commit.sha.slice(0, 8)} ${commit.subject}`}
      style={{ borderTopWidth: first ? 0 : 1 }}
    >
      <GitCommitHorizontal size={17} color="color9" />
      <div {...commitRowColumn}>
        <span {...commitSubject}>
          {commit.subject}
        </span>
        <div {...commitMetadata}>
          <span {...commitRowText}>
            {commit.sha.slice(0, 8)}
          </span>
          <MetaSeparator />
          <span {...commitAgeText}>
            {commitAge(commit.committed_at_ms)}
          </span>
          {commit.links.map((link) => (
            <div {...commitRowBox} key={link.session_id}>
              <span {...commitSessionLabel}>
                {link.session_id === rootSessionId
                  ? 'this session'
                  : sessionLabel(sessionById.get(link.session_id), link.session_id)}
                {link.confidence < 1 ? ` (${Math.round(link.confidence * 100)}%)` : ''}
              </span>
            </div>
          ))}
        </div>
      </div>
      <ChevronRight size={16} color="color8" />
    </UI.Button>
  )
})

const ContributorSection = memo(function ContributorSection({
  contribution,
  files,
  session,
  rootSessionId,
  projectName,
  collapsedFiles,
  onToggleFile,
}: {
  contribution: ApiSessionGitChanges
  files: ChangedFile[]
  session?: SessionRow
  rootSessionId: string
  projectName?: string
  collapsedFiles: ReadonlySet<string>
  onToggleFile: (key: string) => void
}) {
  const additions = files.reduce((sum, file) => sum + file.additions, 0)
  const deletions = files.reduce((sum, file) => sum + file.deletions, 0)
  const own = contribution.session_id === rootSessionId
  return (
    <div {...column}>
      <div
        {...contributorSectionRow}
        style={{ paddingLeft: 16 + Math.min(contribution.depth, 3) * 8 }}
      >
        <div
          {...contributorSectionBox}
          style={{ backgroundColor: own ? 'var(--blue9)' : 'var(--color8)' }}
        />
        <div {...contributorSectionColumn}>
          <span {...contributorSectionText}>
            {own ? 'This session' : sessionLabel(session, contribution.session_id)}
          </span>
          <span {...contributorDetail}>
            {own ? 'direct work' : `child agent, ${files.length} ${files.length === 1 ? 'file' : 'files'}`}
          </span>
        </div>
        <div {...contributorStats}>
          <span {...contributorAdditions}>+{additions}</span>
          <span {...contributorDeletions}>-{deletions}</span>
        </div>
      </div>
      {files.map((file) => {
        const key = `${contribution.session_id}:${file.path}`
        const collapsed = collapsedFiles.has(key)
        return (
          <div {...contributorFile} key={key}>
            <MobileFileDiffHeader
              file={file}
              projectName={projectName}
              onPress={() => onToggleFile(key)}
              accessibilityLabel={`${collapsed ? 'Expand' : 'Collapse'} ${file.path}`}
              actions={collapsed ? <ChevronRight size={15} color="color8" /> : <ChevronDown size={15} color="color8" />}
            />
            {collapsed ? null : file.diff.length ? (
              <MobileFileDiffRows lines={file.diff} filePath={file.path} patch={file.patch} lineKeyPrefix={`${key}:`} />
            ) : (
              <MobileFileDiffEmpty />
            )}
          </div>
        )
      })}
    </div>
  )
})

const EmptySection = memo(function EmptySection({
  testID,
  loading,
  title,
  body,
}: {
  testID?: string
  loading: boolean
  title: string
  body: string
}) {
  if (loading) {
    return (
      <div {...emptySectionColumn} style={{ alignItems: 'stretch' }} data-testid={testID} aria-label="Loading Git activity">
        <PlaceholderLines widths={['48%', '82%', '64%']} height={10} gap={8} />
      </div>
    )
  }
  return (
    <div {...emptySectionColumn} data-testid={testID}>
      <span {...emptySectionText}>{title}</span>
      <span {...emptySectionDescription}>{body}</span>
    </div>
  )
})

function sessionLabel(session: SessionRow | undefined, fallback: string) {
  return session ? sessionDisplaySlug(session) : fallback
}

function commitAge(timestamp: number) {
  const minutes = Math.max(0, Math.floor((Date.now() - timestamp) / 60_000))
  if (minutes < 1) return 'now'
  if (minutes < 60) return `${minutes}m`
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return `${hours}h`
  return `${Math.floor(hours / 24)}d`
}

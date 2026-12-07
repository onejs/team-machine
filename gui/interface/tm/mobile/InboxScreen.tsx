import { MailCheck } from '~/interface/icons/lucide'
import { One, useRouter, type Href, type VirtualListHandle, style } from 'one'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import type {
  InboxFilter,
  InboxGroupBy,
  InboxProjectFilter,
  InboxThread,
} from '~/features/tm/inbox/inboxModel'
import {
  filterCounts,
  filterInboxProject,
  filterItems,
  groupIntoThreads,
  INBOX_ALL_PROJECTS,
  INBOX_UNSORTED_PROJECTS,
} from '~/features/tm/inbox/inboxModel'
import { useInboxItems } from '~/features/tm/inbox/useInbox'
import { useMachines, useProjects } from '~/features/workspace/useWorkspace'
import { answerInboxItem, markInboxRead } from '~/features/tm/inbox/inboxActions'
import { GlassIconButton } from '../GlassIconButton'
import { MobileAnimatedHeader, useMobileHeaderScrollY } from './MobileAnimatedHeader'
import { MobilePaneHeaderTitle } from './MobileHeaderTitleContent'
import { InboxFilterBar } from './InboxFilterBar'
import { InboxThreadRow } from './InboxThreadRow'
import { useBottomChromeInset } from './bottomChromeInset'
import { column, fill, singleLine, textSize } from '~/interface/layout'

const mobileInboxScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const mobileInboxUnreadStatus = style(textSize[3], singleLine, { color: 'var(--color10)' })

const mobileInboxEmpty = style(column, {
  alignItems: 'center',
  justifyContent: 'center',
  padding: 'var(--c-space-10) var(--c-space-6)',
})

const emptyInboxText = style(textSize[4], { color: 'var(--color10)', letterSpacing: -0.2 })

// The Inbox tab: everything agents addressed to the user, grouped into threads.
//
// Share is still its own tab: its screen also holds live ports and shared
// workspace browsing, which are not inbox items and have nowhere else to live
// yet. Folding those into Sites is what lets Share go away.

const INBOX_TITLE_HEIGHT = 76
const INBOX_COMPACT_HEIGHT = 52
const FILTER_ROW_HEIGHT = 40
const FILTER_ROW_TITLE_GAP = 6

export default function InboxScreen() {
  const [groupBy, setGroupBy] = useState<InboxGroupBy>('agent')
  const [filter, setFilter] = useState<InboxFilter>('all')
  const [projectFilter, setProjectFilter] =
    useState<InboxProjectFilter>(INBOX_ALL_PROJECTS)
  const { rows: allRows } = useInboxItems()
  const projects = useProjects()
  const machines = useMachines()
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const scrollY = useMobileHeaderScrollY()
  const headerScrollViewRef = useRef<VirtualListHandle>(null)
  const tabBarInset = useBottomChromeInset()

  const projectNames = useMemo(() => {
    const names = new Map<string, string>()
    for (const project of projects.rows) names.set(project.project_id, project.name)
    return names
  }, [projects.rows])
  const colorSlotByProject = useMemo(() => {
    const slots = new Map<string, number | undefined>()
    for (const project of projects.rows) slots.set(project.project_id, project.color_slot)
    return slots
  }, [projects.rows])
  const projectOptions = useMemo(() => {
    const grouped = new Map<
      string,
      { id: InboxProjectFilter; name: string; count: number; colorSlot?: number }
    >()
    let unsorted = 0
    for (const item of allRows) {
      const projectName = item.project_id ? projectNames.get(item.project_id) : undefined
      if (!projectName) {
        unsorted += 1
        continue
      }
      const id = `project:${projectName}` as InboxProjectFilter
      const current = grouped.get(projectName)
      if (current) {
        current.count += 1
      } else {
        grouped.set(projectName, {
          id,
          name: projectName,
          count: 1,
          colorSlot: item.project_id
            ? colorSlotByProject.get(item.project_id)
            : undefined,
        })
      }
    }
    const options = [
      {
        id: INBOX_ALL_PROJECTS as InboxProjectFilter,
        name: 'All',
        count: allRows.length,
      },
      ...[...grouped.values()].sort(
        (a, b) => b.count - a.count || a.name.localeCompare(b.name)
      ),
    ]
    if (unsorted > 0) {
      options.push({
        id: INBOX_UNSORTED_PROJECTS,
        name: 'Unsorted',
        count: unsorted,
      })
    }
    return options
  }, [allRows, colorSlotByProject, projectNames])
  useEffect(() => {
    if (!projectOptions.some((project) => project.id === projectFilter)) {
      setProjectFilter(INBOX_ALL_PROJECTS)
    }
  }, [projectFilter, projectOptions])
  const projectRows = useMemo(
    () => filterInboxProject(allRows, projectFilter, projectNames),
    [allRows, projectFilter, projectNames]
  )
  const counts = useMemo(() => filterCounts(projectRows), [projectRows])
  const threads = useMemo(
    () => groupIntoThreads(filterItems(projectRows, filter), groupBy, projectNames),
    [filter, groupBy, projectNames, projectRows]
  )
  // rows carry machine_id because that is what the daemon owns and what the
  // cloud projection keys ownership on. `alder-32` is what a person calls it.
  const machineLabels = useMemo(() => {
    const labels = new Map<string, string>()
    for (const machine of machines.rows) labels.set(machine.machine_id, machine.label)
    return labels
  }, [machines.rows])

  // The group mode travels with the key. Grouped by project or kind the key is
  // a human project identity or a kind rather than a thread_key, so the detail
  // has to group the same way to find the same items.
  const openThread = useCallback(
    (threadKey: string) =>
      router.push(
        `/inbox/${encodeURIComponent(threadKey)}?group=${groupBy}&project=${encodeURIComponent(
          projectFilter
        )}` as Href
      ),
    [groupBy, projectFilter, router]
  )

  // Answering from the list row is the point of the whole screen: one tap
  // unblocks the agent parked on the question, with no navigation.
  const handleAnswer = useCallback((itemId: string, optionIndex: number) => {
    return answerInboxItem({ id: itemId, optionIndex })
  }, [])

  const unreadIds = useMemo(
    () => projectRows.filter((item) => item.read_at_ms == null).map((item) => item.item_id),
    [projectRows]
  )
  const markAllRead = useCallback(() => markInboxRead(unreadIds, true), [unreadIds])
  const unreadTotal = unreadIds.length

  return (
    <div {...mobileInboxScreen} data-testid="mobile-inbox-screen">
      <UI.VirtualList
        ref={headerScrollViewRef}
        items={threads}
        itemKey={threadKey}
        estimatedRowHeight={96}
        onSelectItem={One.platform === 'ios' ? (thread) => openThread(thread.threadKey) : undefined}
        contentStyle={{
          paddingTop: insets.top + INBOX_TITLE_HEIGHT + FILTER_ROW_HEIGHT + FILTER_ROW_TITLE_GAP,
          paddingBottom: Math.max(tabBarInset, insets.bottom) + 16,
        }}
        scrollOffset={scrollY}
        empty={<EmptyInbox filter={filter} />}
        renderItem={(thread) => (
          <InboxThreadRow
            thread={thread}
            colorSlot={
              thread.projectId ? colorSlotByProject.get(thread.projectId) : undefined
            }
            machineLabel={
              thread.machineId ? machineLabels.get(thread.machineId) : undefined
            }
            onOpen={openThread}
            onAnswer={handleAnswer}
            listHandlesSelection={One.platform === 'ios'}
          />
        )}
      />

      <MobileAnimatedHeader
        scrollY={scrollY}
        topInset={insets.top + 8}
        titleHeight={INBOX_TITLE_HEIGHT}
        compactHeight={INBOX_COMPACT_HEIGHT}
        leftCompactScale={0.84}
        subHeaderHeight={FILTER_ROW_HEIGHT}
        subHeaderGap={FILTER_ROW_TITLE_GAP}
        scrollViewRef={headerScrollViewRef}
        titleLeftContent={<MobilePaneHeaderTitle title="Inbox" />}
        // deliberately not MobilePaneHeaderCountSubtitle: that one renders
        // "N live <noun>", which is right for sessions and sites and wrong for
        // an inbox. Unread items are not live, they are waiting.
        titleSubtitleContent={
          <span {...mobileInboxUnreadStatus} data-testid="mobile-inbox-unread-status">
            {unreadTotal === 0 ? 'All caught up' : `${unreadTotal} unread`}
          </span>
        }
        titleRightContent={
          <GlassIconButton
            label="Mark all as read"
            onPress={markAllRead}
            disabled={unreadTotal === 0}
            size={38}
          >
            <MailCheck size={18} color="color11" />
          </GlassIconButton>
        }
        subHeader={
          <div {...column} style={{ height: FILTER_ROW_HEIGHT }}>
            <InboxFilterBar
              groupBy={groupBy}
              onGroupByChange={setGroupBy}
              filter={filter}
              onFilterChange={setFilter}
              counts={counts}
              projects={projectOptions}
              projectFilter={projectFilter}
              onProjectFilterChange={setProjectFilter}
            />
          </div>
        }
      />
    </div>
  )
}

const threadKey = (thread: InboxThread) => thread.threadKey

// An empty inbox is the GOOD state and should feel like one. One quiet line,
// no illustration, no call to action. The reward for clearing it is silence.
function EmptyInbox({ filter }: { filter: InboxFilter }) {
  return (
    <div {...mobileInboxEmpty} data-testid="mobile-inbox-empty">
      <span {...emptyInboxText}>
        {filter === 'all' ? 'Nothing needs you' : 'Nothing here'}
      </span>
    </div>
  )
}

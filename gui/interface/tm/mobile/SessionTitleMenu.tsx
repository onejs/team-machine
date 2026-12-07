import { One, style } from 'one'
import * as UI from 'one/ui'
import { Skinned } from 'one/skin'
import { memo, type ReactNode } from 'react'
import { useAppSkinId } from '~/interface/skins/skinPref'
import '../one-ui-menu.css'
import { renderMenuActions, type MenuAction } from '../menuActions'
import { sessionMenuSections } from '../sessionMenuSections'
import { monoText } from '../OverviewMonoLabel'
import { usePendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { column, row, singleLine, textSize } from '~/interface/layout'
import { SESSION_META_PILL_HEIGHT } from '../SessionRowMeta'

// title, branch and info chip stacked. a tap opens the agent info card, a
// long press the session's native menu.
const sessionTitleMenuColumn = style(column, {
  alignItems: 'center',
  gap: 2,
  minWidth: 0,
  flexShrink: 1,
  opacity: { active: '0.55' },
})

const sessionTitleLine = style(row, { alignItems: 'center', justifyContent: 'center', height: 17, minWidth: 0, maxWidth: '100%' })
const sessionBranchLine = style(row, { alignItems: 'center', justifyContent: 'center', height: 13, minWidth: 0, maxWidth: '100%' })
const sessionChipLine = style(row, { alignItems: 'center', justifyContent: 'center', height: SESSION_META_PILL_HEIGHT, minWidth: 0 })

const BRANCH_GAP = -1
const CHIP_GAP = 4
const TITLE_CHIP_GAP = 2

// the capsule's lines and gaps, for the chat's header inset.
export const SESSION_TITLE_LINES_HEIGHT = {
  withBranch: 17 + BRANCH_GAP + 13 + CHIP_GAP + SESSION_META_PILL_HEIGHT,
  withoutBranch: 17 + TITLE_CHIP_GAP + SESSION_META_PILL_HEIGHT,
}

const sessionTitleText = style(textSize[2], singleLine, {
  fontWeight: '700',
  color: 'var(--color12)',
  lineHeight: `${17}px`,
  textAlign: 'center',
})

const sessionBranchText = style(monoText, singleLine, {
  fontSize: 11,
  lineHeight: `${13}px`,
  color: 'var(--color10)',
  minWidth: 0,
  flexShrink: 1,
  textAlign: 'center',
})

const HEADER_TITLE_MAX_WIDTH = 260

export type SessionMenuContent = {
  title: string
  diffFileCount?: number
  onOpenDiff?: () => void
  parents?: readonly { id: string; title: string }[]
  onSelectParent?: (sessionId: string) => void
  onShowInOverview?: () => void
  // the selected session's full action list, authored last so it lands
  // nearest the trigger.
  sessionActions?: readonly MenuAction[]
}

// the session menu's groups, written straight under a Menu or ContextMenu
// popup: both the capsule's long press and the info card's more button.
export function renderSessionMenuGroups({
  title,
  diffFileCount,
  onOpenDiff,
  parents,
  onSelectParent,
  onShowInOverview,
  sessionActions,
}: SessionMenuContent): ReactNode[] {
  const copyName = () => {
    void One.Clipboard.setString(title)
    void One.Haptics.impact('soft')
  }
  const parentRows = parents ?? []
  return [
    <UI.Menu.Group key="actions">
      <UI.Menu.Item key="copy-slug" data-testid="session-title-copy" label="Copy Name" onClick={copyName}>
        Copy Name
      </UI.Menu.Item>
      {onShowInOverview ? (
        <UI.Menu.Item
          key="show-in-overview"
          data-testid="session-title-show-in-overview"
          label="Show in Overview"
          onClick={() => onShowInOverview()}
        >
          Show in Overview
        </UI.Menu.Item>
      ) : null}
      {onOpenDiff && diffFileCount ? (
        <UI.Menu.Item key="open-diff" data-testid="session-title-open-diff" label="Open Diff" onClick={() => onOpenDiff()}>
          Open Diff
          <UI.Menu.ItemSubtitle>{diffFileCount === 1 ? '1 file' : `${diffFileCount} files`}</UI.Menu.ItemSubtitle>
        </UI.Menu.Item>
      ) : null}
    </UI.Menu.Group>,
    parentRows.length ? (
      <UI.Menu.Group key="parents">
        {parentRows.map((parent, index) => (
          <UI.Menu.Item
            key={parent.id}
            data-testid={`session-title-parent:${parent.id}`}
            label={parent.title}
            onClick={() => onSelectParent?.(parent.id)}
          >
            {parent.title}
            {index === 0 ? <UI.Menu.ItemSubtitle>Parent</UI.Menu.ItemSubtitle> : null}
          </UI.Menu.Item>
        ))}
      </UI.Menu.Group>
    ) : null,
    sessionActions?.length ? (
      <UI.Menu.Group key="session-actions">
        {renderMenuActions(sessionMenuSections(sessionActions))}
      </UI.Menu.Group>
    ) : null,
  ]
}

export const SessionTitleMenu = memo(function SessionTitleMenu({
  menu,
  branchLabel,
  launchId,
  chip,
  onOpenInfo,
}: {
  menu: SessionMenuContent
  branchLabel: string
  launchId?: string
  chip?: ReactNode
  // a tap opens the agent info card; the header measures its own capsule.
  onOpenInfo?: () => void
}) {
  const { title } = menu
  const launch = usePendingSessionLaunch(launchId)
  const starting = launch && !launch.projected
  const skinId = useAppSkinId()
  const hardwareSkin = skinId === 'hardware' || skinId === 'chrome'
  const displayTitle = `${title}${starting ? (launch.error ? ' (failed)' : ' (starting…)') : ''}`
  const lcdLit = displayTitle.toUpperCase().replace(/ /g, '!')
  const lcdGhost = lcdLit.replace(/[^.:]/g, '~')

  return (
    <UI.ContextMenu.Root>
      <UI.ContextMenu.Trigger
        {...sessionTitleMenuColumn}
        style={{
          maxWidth: hardwareSkin ? 350 : HEADER_TITLE_MAX_WIDTH,
          gap: hardwareSkin ? 3 : 0,
          alignItems: skinId === 'retro' ? 'flex-start' : undefined,
        }}
        data-testid="session-title-menu"
        role="button"
        aria-label={onOpenInfo ? `${title}. Agent info` : title}
        onClick={onOpenInfo}
      >
        <div {...sessionTitleLine} style={hardwareSkin ? { height: 22 } : undefined}>
          {skinId === 'hardware' ? (
            <div style={{ position: 'relative', display: 'flex', alignItems: 'center', justifyContent: 'center' }}>
              <Skinned
                as="span"
                skin="chat.header.title-ghost"
                aria-hidden
                style={{ fontSize: 14, lineHeight: '18px', whiteSpace: 'nowrap' }}
              >
                {lcdGhost}
              </Skinned>
              <Skinned
                as="span"
                skin="chat.header.title"
                style={{ position: 'absolute', top: 0, left: 0, fontSize: 14, lineHeight: '18px', whiteSpace: 'nowrap' }}
              >
                {lcdLit}
              </Skinned>
            </div>
          ) : skinId === 'chrome' ? (
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', gap: 6 }}>
              <Skinned skin="overview.led" state={{ lit: true }} style={{ flexShrink: 0 }} />
              <Skinned
                as="span"
                skin="chat.header.title"
                style={{ fontSize: 15, lineHeight: '19px', whiteSpace: 'nowrap' }}
              >
                {displayTitle}
              </Skinned>
            </div>
          ) : (
            <Skinned as="span" skin="retro.timeline.title" {...sessionTitleText}>{displayTitle}</Skinned>
          )}
        </div>
        {branchLabel ? (
          <div {...sessionBranchLine} data-testid="session-header-branch" style={hardwareSkin ? undefined : { marginTop: BRANCH_GAP }}>
            <Skinned as="span" skin="chat.header.subtitle" {...sessionBranchText}>{branchLabel}</Skinned>
          </div>
        ) : null}
        {chip ? (
          <div {...sessionChipLine} data-testid="session-header-chip" style={hardwareSkin ? undefined : { marginTop: branchLabel ? CHIP_GAP : TITLE_CHIP_GAP }}>
            {chip}
          </div>
        ) : null}
      </UI.ContextMenu.Trigger>
      <UI.ContextMenu.Popup data-testid="session-title-menu-content">{renderSessionMenuGroups(menu)}</UI.ContextMenu.Popup>
    </UI.ContextMenu.Root>
  )
})

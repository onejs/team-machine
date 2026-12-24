import { style, systemColor, useSafeAreaInsets, useWindowSize } from 'one'
import * as UI from 'one/ui'
import { memo, useMemo, useState } from 'react'
import { column } from '~/interface/layout'
import { WidgetEditor } from '../../../widgets/WidgetEditor'
import { WidgetSurfaceView } from '../../../widgets/WidgetSurfaceView'
import { NO_WIDGETS, useSurfaceWidgets } from '../../../widgets/widgetLayout'
import { useCoverDisplay } from '../../coverDisplay'
import { DOCK_SHEET_MIN_HEIGHT } from '../DockSheet.native'
import { TabStack, type TabHeaderRightItems } from '../TabStack.native'
import { useDockBesideChat } from '../dockSheetColumn'

// the Dashboard: the owner's widgets, each titled and opening its page. Edit
// adds and removes them; a long press on one sizes or removes it.
export const WidgetDashboard = memo(function WidgetDashboard({ active, title }: { active: boolean; title?: string }) {
  const insets = useSafeAreaInsets()
  // the open Duo's sheet is only as wide as its list
  const inColumn = useDockBesideChat() && !title
  const lanes = useWindowSize().width >= 768 && !inColumn ? 2 : 1
  const coverDisplay = useCoverDisplay()
  const empty = useSurfaceWidgets('dashboard').length === 0
  const [editing, setEditing] = useState(false)
  const editItems = useMemo<TabHeaderRightItems>(() => ({ tintColor }) => [{
    type: 'button',
    identifier: 'dashboard-edit',
    label: 'Edit',
    'aria-label': 'Edit Widgets',
    icon: { type: 'sfSymbol', name: 'square.grid.2x2' },
    tintColor,
    onClick: () => setEditing(true),
  }], [])
  const page = (
    <>
      {/* a list's inset, not padding, lets the header stay clear until content reaches it */}
      <UI.VirtualList
        data-testid={active ? 'widget-dashboard' : undefined}
        items={NO_ROWS}
        itemKey={String}
        renderItem={() => null}
        estimatedRowHeight={1}
        contentInset={{ top: (title ? insets.top : 0) + 8, bottom: insets.bottom }}
        contentStyle={{ paddingLeft: insets.left + EDGE, paddingRight: insets.right + EDGE, paddingBottom: DOCK_SHEET_MIN_HEIGHT + 24 }}
        header={
          <div {...pageRoot}>
            {title ? null : (
              // a raised sheet has no header, so Edit sits at the top of the page
              <button type="button" {...editButton} aria-label="Edit Widgets" onClick={() => setEditing(true)}>Edit</button>
            )}
            {empty ? <div {...emptyText}>{NO_WIDGETS}</div> : null}
            <WidgetSurfaceView surface="dashboard" frame="titled" active={active} lanes={lanes} stacked={coverDisplay || inColumn} />
          </div>
        }
      />
      <WidgetEditor surface="dashboard" open={editing} onClose={() => setEditing(false)} />
    </>
  )
  return title ? <TabStack title={title} headerRightItems={editItems}>{page}</TabStack> : page
})

const NO_ROWS: readonly string[] = []
// with a widget's own 16 its text starts on the page title's edge
const EDGE = 4
const pageRoot = style(column, { gap: 18 })
const emptyText = style({ paddingInline: 4, paddingTop: 24, fontSize: 17, lineHeight: '22px', color: systemColor.secondaryLabel })
const editButton = style({
  alignSelf: 'flex-end',
  paddingInline: 16,
  borderWidth: 0,
  backgroundColor: 'transparent',
  fontSize: 17,
  lineHeight: '22px',
  color: systemColor.systemBlue,
  opacity: { default: 1, active: 0.5 },
})

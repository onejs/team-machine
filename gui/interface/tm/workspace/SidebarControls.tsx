import { style } from 'one'
import { row } from '~/interface/layout'
import { PanelLeft } from '~/interface/icons/lucide'
import { SectionStrip } from './SectionNavigation'
import type { ShellTab } from './sections'

const controls = style(row, { alignItems: 'center', flexShrink: 0, gap: 8 })
const toggleButton = style(row, {
  width: 24,
  height: 28,
  padding: 0,
  borderWidth: 0,
  borderRadius: 8,
  alignItems: 'center',
  justifyContent: 'center',
  color: 'var(--color10)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})

// a hidden sidebar's way back; an open one hides from its shortcut or the command palette
export function SidebarControls({ tab, toggle, onSelect }: {
  tab: ShellTab
  toggle(): void
  onSelect(tab: ShellTab): void
}) {
  return (
    <div {...controls}>
      <button
        {...toggleButton}
        type="button"
        aria-label="Show Sidebar"
        aria-controls="workspace-sidebar"
        aria-expanded={false}
        onClick={toggle}
      >
        <PanelLeft size={17} color="color10" />
      </button>
      <SectionStrip tab={tab} compact onSelect={onSelect} />
    </div>
  )
}

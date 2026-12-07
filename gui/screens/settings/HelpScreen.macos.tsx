import { style } from 'one'
import { memo } from 'react'
import { column, fill, quietScroll, scrollY } from '~/interface/layout'
import { desktopCommands } from '~/interface/tm/desktopCommands'
import { formatShortcutGlyphs, useMacShortcutOverrides } from '~/interface/tm/macPrefs'
import { settingsNote, settingsProse } from './SettingsScreenRows'

const helpScroll = style(column, fill, scrollY, quietScroll)
const helpColumn = style(column, { gap: 20, paddingLeft: 28, paddingRight: 28, paddingTop: 12, paddingBottom: 32 })
const helpSection = style(column, { gap: 6 })
const helpHeading = style(settingsProse, { fontWeight: '600' })

const sections = [
  {
    title: 'Chats',
    body: 'Start a chat in a project to give a coding agent work. Select that chat in the sidebar to see its progress and send follow-up messages.',
  },
  {
    title: 'Terminal',
    body: 'Switch between Chat and Terminal in the toolbar for two views of the same session. The terminal shows the live command line and can open in its own window.',
  },
  {
    title: 'Feed',
    body: 'Find questions, updates, and shares from your sessions. Open an item to respond or review what the agent sent.',
  },
]

const shortcuts = [
  'chat.new', 'workspace.chats', 'workspace.feed', 'chat.previous', 'chat.next', 'terminal.detach',
] as const

// the help window's title bar names it, so the screen is the prose alone
export const HelpScreen = memo(function HelpScreen() {
  const overrides = useMacShortcutOverrides()
  return (
    <div {...helpScroll} data-testid="help-screen">
      <div {...helpColumn}>
        <span {...settingsNote}>
          Team Machine lets you run coding agents on your computers and manage their work from your Mac.
        </span>
        {sections.map(({ title, body }) => (
          <div {...helpSection} key={title}>
            <span {...helpHeading}>{title}</span>
            <span {...settingsProse}>{body}</span>
          </div>
        ))}
        <div {...helpSection}>
          <span {...helpHeading}>Keyboard shortcuts</span>
          {shortcuts.map((id) => {
            const { label, shortcut } = desktopCommands.commands[id]
            return (
              <span {...settingsProse} key={id}>
                {label} ({formatShortcutGlyphs(overrides[id] || shortcut)})
              </span>
            )
          })}
        </div>
      </div>
    </div>
  )
})

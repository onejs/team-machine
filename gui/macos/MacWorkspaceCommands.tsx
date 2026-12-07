import { useFocusEffect } from 'one'
import { macOS } from 'one/macos'
import { normalizeShortcutBinding, useMacShortcutOverrides } from '~/interface/tm/macPrefs'

export function MacWorkspaceShortcutBindings() {
  const commands = macOS.AppCommands
  const overrides = useMacShortcutOverrides()
  useFocusEffect(() => {
    const bindings = Object.entries(overrides)
      .map(([id, raw]) => ({ id, key: normalizeShortcutBinding(raw) }))
      .filter(({ key }) => Boolean(key))
    commands.configure({ bindings, menus: [] })
    return () => commands.configure({ bindings: [], menus: [] })
  }, [commands, overrides])
  return null
}

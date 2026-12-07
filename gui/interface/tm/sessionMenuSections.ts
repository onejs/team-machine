import { loadMenuActions, type MenuAction } from './menuActions'

const CONTROL_ACTION_IDS = new Set(['final-updates', 'session-effort', 'session-speed', 'toggle-fast-mode'])
const LIFECYCLE_ACTION_IDS = new Set(['restart-session', 'resume-session', 'close-session'])

// a session's actions as every session menu groups them: everyday actions, then
// controls, then lifecycle last, as menus end on their destructive item. a menu opening upward from a bottom bar passes reverse, so the
// order reads the same from its trigger. a lazy submenu loads here, so call this only
// while the menu is open.
export function sessionMenuSections(
  actions: readonly MenuAction[],
  { reverse = false, prepend = [] }: { reverse?: boolean; prepend?: readonly MenuAction[] } = {}
): MenuAction[] {
  const lifecycle: MenuAction[] = []
  const controls: MenuAction[] = []
  const rest: MenuAction[] = [...prepend]
  for (const action of loadMenuActions(actions)) {
    if (action.kind === 'separator') continue
    if (LIFECYCLE_ACTION_IDS.has(action.id)) lifecycle.push(action)
    else if (CONTROL_ACTION_IDS.has(action.id)) controls.push(action)
    else rest.push(action)
  }
  const groups = [rest, controls, lifecycle].filter((group) => group.length > 0)
  const ordered = reverse ? groups.reverse() : groups
  return ordered.map((group, index) => ({
    kind: 'section',
    id: `session-section-${index}`,
    items: reverse ? [...group].reverse() : group,
  }))
}

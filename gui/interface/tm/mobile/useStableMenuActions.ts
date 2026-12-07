// preserve action identities while keeping their handlers current.
import { useInsertionEffect, useLayoutEffect, useMemo, useRef, type DependencyList } from 'react'

import { loadMenuActions, type MenuAction } from '../menuActions'

// The session menu is rebuilt from every session row, so each activity tick
// hands the native menu a new tree and it re-walks every item (the Move list
// alone is ~90) even though nothing it shows changed. This keeps the tree's
// identity while what it shows is unchanged, and routes each item to the
// newest handler so a held tree never acts on a stale session.
//
// loaded menus capture their inputs in rawActions so their native submenus
// are ready before opening. Row menus keep their loaders lazy.
export function useStableMenuActions(rawActions: readonly MenuAction[], loaded = false) {
  'use no memo'
  const latest = useRef<MenuSnapshot | undefined>(undefined)
  const next = useMemo(() => {
    const actions = loaded ? loadMenuActions(rawActions) : rawActions
    const previous = latest.current
    const bindings = new Map<string, MenuAction>()
    indexActions(actions, '', bindings)
    const menu = previous && sameMenu(previous.actions, actions)
      ? previous.menu
      : bind(actions, '', latest)
    return { actions, bindings, menu }
  }, [loaded, rawActions])
  useInsertionEffect(() => {
    latest.current = next
  }, [next])
  return next.menu
}

// Plain data held while its content is unchanged.
export function useStableValue<T>(value: T): T {
  'use no memo'
  const ref = useRef<{ input: T; value: T; signature: string } | undefined>(undefined)
  const previous = ref.current
  if (previous && Object.is(previous.input, value)) return previous.value
  const signature = JSON.stringify(value)
  if (previous && previous.signature === signature) {
    previous.input = value
    return previous.value
  }
  ref.current = { input: value, value, signature }
  return value
}

// Data held while the fields its reader uses are unchanged. The signature names
// those fields; everything else in the value may be stale while it is held.
export function useStableBySignature<T>(value: T, signature: string): T {
  'use no memo'
  // keyed on the signature on purpose: it is the content the reader uses
  return useMemo(() => value, [signature])
}

// Compute the next value from the previous committed value so callers can reuse
// the prior reference when structural equality holds without reading refs during
// render in the enclosing component.
export function useHeldValue<T>(next: (previous: T | undefined) => T, deps: DependencyList): T {
  'use no memo'
  const ref = useRef<T | undefined>(undefined)
  const value = useMemo(() => next(ref.current), deps)
  useLayoutEffect(() => {
    ref.current = value
  }, [value])
  return value
}

type MenuSnapshot = {
  actions: readonly MenuAction[]
  bindings: ReadonlyMap<string, MenuAction>
  menu: MenuAction[]
}

function indexActions(actions: readonly MenuAction[], path: string, bindings: Map<string, MenuAction>) {
  for (const action of actions) {
    if (action.kind === 'separator') continue
    const key = `${path}/${action.id}`
    bindings.set(key, action)
    if (action.kind === 'submenu' || action.kind === 'section') indexActions(action.items, key, bindings)
  }
}

function sameMenu(a: readonly MenuAction[], b: readonly MenuAction[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  return a.every((item, index) => {
    const next = b[index]!
    if (item === next) return true
    if (item.id !== next.id) return false
    if (item.kind === 'separator' || next.kind === 'separator') return item.kind === next.kind
    if (item.kind === 'section' || next.kind === 'section') {
      return item.kind === 'section' && next.kind === 'section' && item.title === next.title && sameMenu(item.items, next.items)
    }
    if (item.title !== next.title || item.subtitle !== next.subtitle || item.disabled !== next.disabled) return false
    if (item.kind === 'submenu' || next.kind === 'submenu') {
      return item.kind === 'submenu' && next.kind === 'submenu' &&
        !!item.loadItems === !!next.loadItems && sameMenu(item.items, next.items)
    }
    return item.checked === next.checked && item.destructive === next.destructive
  })
}

function bind(
  actions: readonly MenuAction[],
  path: string,
  latest: { current: MenuSnapshot | undefined }
): MenuAction[] {
  return actions.map((action) => {
    const key = `${path}/${action.id}`
    if (action.kind === 'separator') return action
    if (action.kind === 'section') return { ...action, items: bind(action.items, key, latest) }
    if (action.kind === 'submenu') {
      const items = bind(action.items, key, latest)
      if (!action.loadItems) return { ...action, items }
      return {
        ...action,
        items,
        loadItems: () => {
          const current = latest.current?.bindings.get(key)
          return current?.kind === 'submenu' ? current.loadItems?.() ?? [] : []
        },
      }
    }
    return {
      ...action,
      onSelect: () => {
        const current = latest.current?.bindings.get(key)
        if (current && (current.kind ?? 'action') === 'action' && 'onSelect' in current) current.onSelect()
      },
    }
  })
}

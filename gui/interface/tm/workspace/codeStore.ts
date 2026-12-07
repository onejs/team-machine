import { createContext, createElement, useContext, useState, useSyncExternalStore, type PropsWithChildren } from 'react'
import type { CodeWorkspace } from '~/screens/tabs/CodeTab'

function createStore() {
  let value: CodeWorkspace | undefined
  const listeners = new Set<() => void>()
  return {
    get: () => value,
    set(next: CodeWorkspace | undefined) {
      if (Object.is(value, next)) return
      value = next
      for (const listener of listeners) listener()
    },
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => { listeners.delete(listener) }
    },
  }
}

const CodeStore = createContext<ReturnType<typeof createStore> | null>(null)

export function CodeStoreProvider({ children }: PropsWithChildren) {
  const [store] = useState(createStore)
  return createElement(CodeStore.Provider, { value: store }, children)
}

export function useCodeStore() {
  const store = useContext(CodeStore)
  if (!store) throw new Error('Code panes require a workspace')
  return store
}

export function useCodeWorkspace() {
  const store = useCodeStore()
  return useSyncExternalStore(store.subscribe, store.get, store.get)
}

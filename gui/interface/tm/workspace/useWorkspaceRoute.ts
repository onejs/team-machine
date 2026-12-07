import type { Href } from 'one'

const keepWorkspaceRoute = (_href: Href) => false

export function useWorkspaceRoute() {
  return keepWorkspaceRoute
}

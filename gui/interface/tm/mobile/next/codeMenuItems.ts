import type { SFSymbolName } from 'one'

// the Code tab's native options menu as plain data, so the empty-list contract
// stays testable: One's Swift.Menu throws on a picker with no children, which
// redboxes the whole index route the shell mounts.
export interface CodeMenuRepository {
  id: string
  name: string
}

export interface CodeMenuSource {
  id: string
  title: string
}

export type CodeMenuItem =
  | { type: 'action'; id: string; title: string; systemImage?: SFSymbolName; disabled?: boolean }
  | {
      type: 'picker'
      id: string
      title: string
      selection: string
      children: { type: 'action'; id: string; title: string }[]
    }

export function buildCodeMenuItems(input: {
  repositories: CodeMenuRepository[]
  repositoryId: string | undefined
  sources: CodeMenuSource[]
  sourceId: string | undefined
  loading: boolean
}): CodeMenuItem[] {
  const repository = input.repositories.find((row) => row.id === input.repositoryId) ?? input.repositories[0]
  const primary = input.sources.find((row) => row.id === input.sourceId) ?? input.sources[0]
  return [
    // a picker with no children throws inside Swift.Menu, so each picker only
    // shows once its rows exist: before Zero syncs, the menu holds Refresh alone.
    ...(repository
      ? [
          {
            type: 'picker',
            id: 'repository',
            title: 'Repository',
            selection: repository.id,
            children: input.repositories.map((row) => ({ type: 'action', id: row.id, title: row.name })),
          } satisfies CodeMenuItem,
        ]
      : []),
    ...(repository && primary
      ? [
          {
            type: 'picker',
            id: 'source',
            title: 'Connect Through',
            selection: primary.id,
            children: input.sources.map((row) => ({ type: 'action', id: row.id, title: row.title })),
          } satisfies CodeMenuItem,
        ]
      : []),
    {
      type: 'action',
      id: 'refresh',
      title: input.loading ? 'Checking remote…' : 'Refresh',
      systemImage: 'arrow.clockwise',
      disabled: input.loading || !repository,
    },
  ]
}

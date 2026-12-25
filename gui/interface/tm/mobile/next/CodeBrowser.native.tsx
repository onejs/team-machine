import { PlaceholderLines } from '~/interface/Loader'
import { One, Stack, style, systemColor, useHeaderHeight, useRouter, useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { memo, useCallback, useMemo } from 'react'
import { column, fill, row } from '~/interface/layout'
import { fetchWorkspaceSource, fetchWorkspaceTree, type WorkspaceEntry } from '~/features/workspace/workspaceFiles'
import { inferLanguageFromPath, tokenizeCode, type CodeLine as HighlightedCodeLine, type CodeScope } from 'one/code'
import { useWorkspaceRead, type Read } from '../../codeState'
import { formatByteCount } from '../../overviewModel'
import { RowLabel } from './RowButton.native'
import { InsetListRow } from './InsetListRow.native'
import { useSheetEdges, useSheetPageTop, useSheetPush, useSheetSelection } from './SheetStack.native'

const Swift = iOS
const LINE_HEIGHT = 18
const GUTTER = 44
const CODE_FILE_PLACEHOLDER_LINES = ['46%', '88%', '72%', '94%', '60%'] as const

const codeFile = style(column, fill)

const codeLine = style(row, { paddingRight: 12 })

export function useWorkspaceTree(projectId: string | undefined, path: string) {
  return useWorkspaceRead(`tree:${projectId}:${path}`, (client) =>
    projectId ? fetchWorkspaceTree(client, projectId, path) : Promise.resolve([] as WorkspaceEntry[]),
  )
}

export function useOpenWorkspaceEntry(projectId: string | undefined, folder: string) {
  const router = useRouter()
  const push = useSheetPush()
  return useCallback((entry: WorkspaceEntry) => {
    if (!projectId) return
    void One.Haptics.selection()
    const path = folder ? `${folder}/${entry.name}` : entry.name
    if (push) {
      push({
        reading: !entry.dir,
        title: entry.name,
        content: entry.dir ? <CodeFolder projectId={projectId} path={path} /> : <CodeFile projectId={projectId} path={path} />,
      })
      return
    }
    void router.push({
      pathname: entry.dir ? '/code/folder/[projectId]/[path]' : '/code/file/[projectId]/[path]',
      params: { projectId, path },
    })
  }, [folder, projectId, push, router])
}

export const WorkspaceEntryLabel = memo(function WorkspaceEntryLabel({ entry }: { entry: WorkspaceEntry }) {
  return (
    <RowLabel
      label={entry.name}
      subtitle={entry.dir || entry.size == null ? undefined : formatByteCount(entry.size)}
      symbol={entry.dir ? 'folder.fill' : fileSymbol(entry.name)}
      symbolColor={entry.dir ? 'blue' : 'secondary'}
      chevron={entry.dir}
    />
  )
})

const entryKey = (entry: WorkspaceEntry) => entry.name

export function readStatusRow(read: Read<unknown>, empty: string) {
  if (read.status === 'loading') return <Swift.ProgressView />
  if (read.status === 'error')
    return <Swift.Text text={read.message} swiftStyle={{ foregroundStyle: systemColor.systemRed }} />
  if (Array.isArray(read.value) && read.value.length === 0)
    return <Swift.Text text={empty} swiftStyle={{ foregroundStyle: systemColor.secondaryLabel }} />
  return null
}

// one folder of a checkout, pushed from the Code tab or a parent folder, under
// a native bar titled with its name.
export function CodeFolderScreen({ projectId, path }: { projectId: string; path: string }) {
  return (
    <>
      <Stack.Screen options={{ title: path.split('/').pop() || 'Files' }} />
      <CodeFolder projectId={projectId} path={path} top={useHeaderHeight()} />
    </>
  )
}

// without `top` the folder is a page in a sheet, whose rows sit straight on its glass.
function CodeFolder({ projectId, path, top }: { projectId: string; path: string; top?: number }) {
  const tree = useWorkspaceTree(projectId, path)
  const open = useOpenWorkspaceEntry(projectId, path)
  const insets = useSafeAreaInsets()
  const edges = useSheetEdges()
  const { selectedKey, select } = useSheetSelection()
  const flat = top === undefined
  const sheetTop = useSheetPageTop()
  const entries = tree.status === 'ready' ? tree.value : []
  return (
      <UI.VirtualList
        data-testid="code-folder"
        items={entries}
        itemKey={entryKey}
        onSelectItem={(entry) => {
          select(entryKey(entry))
          open(entry)
        }}
        selectedKey={selectedKey}
        renderItem={(entry, index) => (
          <InsetListRow first={index === 0} last={index === entries.length - 1} gap={0} flat={flat}>
            <WorkspaceEntryLabel entry={entry} />
          </InsetListRow>
        )}
        estimatedRowHeight={46}
        contentInset={{ top: flat ? sheetTop + 8 : top + 16, bottom: insets.bottom }}
        contentStyle={edges}
        // the table's empty slot is its full-viewport background, which ignores
        // the bar's inset; the status row leads the content instead.
        header={entries.length ? undefined : (
          <div {...column}>
            <InsetListRow first last gap={0} flat={flat}>{readStatusRow(tree, 'Empty folder')}</InsetListRow>
          </div>
        )}
        footer={(
          // VirtualList applies contentStyle horizontal padding to the footer slot too;
          // 16pt aligns the path with InsetListRow's inner content edge.
          <Swift.Text
            text={path}
            swiftStyle={{ foregroundColor: 'secondary', font: 'footnote', paddingTop: 8, paddingLeading: flat ? 0 : 16, paddingTrailing: flat ? 0 : 16 }}
          />
        )}
      />
  )
}

// one file's text, highlighted via one/code across the full file so multi-line
// comments and template strings keep state, while VirtualList only mounts visible lines.
export function CodeFileScreen({ projectId, path }: { projectId: string; path: string }) {
  return (
    <>
      <Stack.Screen options={{ title: path.split('/').pop() ?? path }} />
      <CodeFile projectId={projectId} path={path} top={useHeaderHeight()} />
    </>
  )
}

function CodeFile({ projectId, path, top: headerHeight }: { projectId: string; path: string; top?: number }) {
  const sheetTop = useSheetPageTop()
  const top = headerHeight ?? sheetTop
  const edges = useSheetEdges()
  const source = useWorkspaceRead(`file:${projectId}:${path}`, (client) => fetchWorkspaceSource(client, projectId, path))
  const insets = useSafeAreaInsets()
  const lines = useMemo(
    () => (source.status === 'ready' ? tokenizeCode(source.value, inferLanguageFromPath(path)) : []),
    [path, source],
  )
  return (
    <div {...codeFile} data-testid="code-file">
      {source.status === 'loading' ? (
        <div {...codeStatus} style={{ marginTop: top + 20, ...edges, width: '100%' }}>
          <PlaceholderLines widths={CODE_FILE_PLACEHOLDER_LINES} height={11} gap={10} surfaceHeight={96} />
        </div>
      ) : source.status === 'error' ? (
        <span {...codeError} style={{ marginTop: top + 40 }}>
          {source.message}
        </span>
      ) : (
        <UI.VirtualList
          items={lines}
          itemKey={lineKey}
          initialRowCount={60}
          overscan={5}
          estimatedRowHeight={LINE_HEIGHT}
          contentStyle={{ paddingTop: top + 8, paddingBottom: 24 + insets.bottom, paddingLeft: insets.left, paddingRight: insets.right }}
          renderItem={(tokens, index) => <CodeLine number={index + 1} tokens={tokens} />}
        />
      )}
    </div>
  )
}

const lineKey = (_: HighlightedCodeLine, index: number) => String(index)

const CodeLine = memo(function CodeLine({ number, tokens }: { number: number; tokens: HighlightedCodeLine }) {
  return (
    <div {...codeLine}>
      <span {...codeNumber}>{number}</span>
      <span {...codeText}>
        {tokens.length ? (
          tokens.map((token, index) => (
            <span key={index} style={TOKEN_STYLE[token.scope]}>
              {token.text}
            </span>
          ))
        ) : (
          ' '
        )}
      </span>
    </div>
  )
})

const fileSymbol = (name: string) => {
  const ext = name.split('.').pop()?.toLowerCase() ?? ''
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'heic'].includes(ext)) return 'photo' as const
  if (['md', 'mdx', 'txt'].includes(ext)) return 'doc.text' as const
  if (['json', 'yaml', 'yml', 'toml', 'lock'].includes(ext)) return 'doc.badge.gearshape' as const
  return 'chevron.left.forwardslash.chevron.right' as const
}

const TOKEN_STYLE: Record<CodeScope, { color?: string; fontWeight?: '600'; fontStyle?: 'italic' }> = {
  plain: {},
  keyword: { color: systemColor.systemPink, fontWeight: '600' },
  string: { color: systemColor.systemGreen },
  comment: { color: systemColor.secondaryLabel, fontStyle: 'italic' },
  number: { color: systemColor.systemOrange },
  type: { color: systemColor.systemTeal },
  function: { color: systemColor.systemBlue },
  property: { color: systemColor.systemIndigo },
  operator: { color: systemColor.secondaryLabel },
  punctuation: { color: systemColor.secondaryLabel },
  tag: { color: systemColor.systemRed },
  attribute: { color: systemColor.systemPurple },
  inserted: { color: systemColor.systemGreen },
  deleted: { color: systemColor.systemRed },
}

const codeStatus = style(column, { alignItems: 'center' })
const codeError = style({ display: 'block', textAlign: 'center', color: systemColor.systemRed, paddingLeft: 16, paddingRight: 16 })
const codeNumber = style({
  width: GUTTER,
  flexShrink: 0,
  paddingRight: 10,
  boxSizing: 'border-box',
  textAlign: 'right',
  fontFamily: 'Menlo',
  fontSize: 11,
  lineHeight: `${LINE_HEIGHT}px`,
  color: systemColor.tertiaryLabel,
})
const codeText = style({
  flex: 1,
  minWidth: 0,
  whiteSpace: 'pre-wrap',
  overflowWrap: 'anywhere',
  fontFamily: 'Menlo',
  fontSize: 12,
  lineHeight: `${LINE_HEIGHT}px`,
  color: systemColor.label,
})

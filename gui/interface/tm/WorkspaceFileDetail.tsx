import { memo } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import { inferLanguageFromPath } from 'one/code'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { ChangedFile, DiffLine, ShareItem } from '~/features/tm/types'
import { column, fill, textSize } from '~/interface/layout'
import { PlaceholderLines } from '~/interface/Loader'
import type { Read } from './codeState'
import { hasFileDiff } from './diffPatch'
import { MarkdownPreview } from './MarkdownPreview'
import { MobileFileDiffHeader, MobileFileDiffRows, MobileFileDiffScrollView } from './MobileFileDiff'
import { useShareFileResource } from './shareFileResource'
import { isMarkdownPath } from './shareMedia'
import { shareFileViewUrl } from './shareUrls'
import { useShadowScheme } from './style'

const notice = style(textSize[3], { padding: '16px 12px', color: 'var(--color10)' })
const loadingStage = style(column, { padding: '20px 16px', maxWidth: 520, width: '100%' })
const WORKSPACE_FILE_PLACEHOLDER_LINES = ['44%', '88%', '72%', '92%', '58%'] as const
const body = style(column, fill, { minHeight: 0 })
const imageView = style({ width: '100%', height: '100%', objectFit: 'contain', padding: 12 })

// a checkout image fetched only once its detail opens.
function WorkspaceImage({ item }: { item: ShareItem }) {
  const connection = useTeamMachineConnectionValue()
  const viewUrl = cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, item)
  const { uri, loading, error } = useShareFileResource({ item, viewUrl })
  if (uri) return <img {...imageView} src={uri} alt={item.title} />
  if (loading) {
    return (
      <div {...loadingStage} aria-label="Loading image">
        <PlaceholderLines widths={WORKSPACE_FILE_PLACEHOLDER_LINES} height={11} gap={10} surfaceHeight={88} />
      </div>
    )
  }
  return <span {...notice}>{error ?? 'Preview unavailable for this file'}</span>
}

export const WorkspaceFileDetail = memo(function WorkspaceFileDetail({
  path, file, source, loadingDiff, inlineDiff, projectName, bottomInset, image,
}: {
  path: string
  image?: ShareItem
  file?: ChangedFile
  source?: Read<string>
  loadingDiff?: boolean
  inlineDiff?: DiffLine[]
  projectName?: string
  bottomInset?: number
}) {
  const scheme = useShadowScheme()
  if (image) return <WorkspaceImage item={image} />
  const diff = file && hasFileDiff(file) ? file : undefined
  const content = source?.status === 'ready' ? source.value : undefined
  if (content === undefined && !diff && (loadingDiff || source?.status === 'loading')) {
    return (
      <div {...loadingStage} aria-label="Loading file">
        <PlaceholderLines widths={WORKSPACE_FILE_PLACEHOLDER_LINES} height={11} gap={10} surfaceHeight={88} />
      </div>
    )
  }
  return (
    <div {...body}>
      {diff ? <MobileFileDiffHeader file={diff} projectName={projectName} showPath={false} /> : null}
      <MobileFileDiffScrollView bottomInset={bottomInset}>
        {diff ? (
          <MobileFileDiffRows lines={diff.diff} filePath={diff.path} patch={diff.patch} bg={null} />
        ) : content ? (
          isMarkdownPath(path) ? (
            <MarkdownPreview source={content} transparent fitContent />
          ) : (
            <UI.Code code={content} language={inferLanguageFromPath(path)} showLineNumbers theme={scheme} />
          )
        ) : inlineDiff?.some((line) => line.kind === 'add' || line.kind === 'del') ? (
          <MobileFileDiffRows lines={inlineDiff} filePath={path} bg={null} />
        ) : (
          <span {...notice}>{content === '' ? 'Empty file' : 'Preview unavailable for this file'}</span>
        )}
      </MobileFileDiffScrollView>
    </div>
  )
})

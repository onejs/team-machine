import { One } from 'one'
import { NSApplication_ModalResponse, NSSavePanel } from 'one/macos/AppKit'
import { FileManager, NSURL, UUID } from 'one/macos/Foundation'
import {
  cloudConnectionMode,
  streamActiveCloudResource,
  streamActiveCloudWorkspaceFile,
} from '~/features/tm/cloud/cloudConnectionRuntime'
import { shareFileExtension } from './shareCacheModel'
import type { ShareItem } from '~/features/tm/types'
import { openExternalUrl } from '~/interface/platform/siteActions'

const { Directory, File } = One.FileSystem
const WRITE_CHUNK_BYTES = 256 * 1024

function suggestedFileName(item: ShareItem): string {
  const fromPath = item.path?.split('/').filter(Boolean).pop()
  const raw = (fromPath || item.title || 'download').trim()
  const sanitized = raw.replace(/[/:\\]/g, '-')
  return sanitized || 'download'
}

async function appendBytes(file: InstanceType<typeof File>, chunk: Uint8Array): Promise<void> {
  for (let offset = 0; offset < chunk.length; offset += WRITE_CHUNK_BYTES) {
    await file.write(chunk.subarray(offset, offset + WRITE_CHUNK_BYTES), { append: true })
  }
}

async function streamShareToTempFile(
  file: InstanceType<typeof File>,
  item: ShareItem,
  options?: { viewUrl?: string; localUri?: string }
): Promise<boolean> {
  if (cloudConnectionMode() === 'edge') {
    const sink = {
      onPrelude(prelude: { readonly status: number }) {
        if (prelude.status < 200 || prelude.status >= 300) {
          throw new Error(`cloud shared file read failed: ${prelude.status}`)
        }
      },
      onChunk: (chunk: Uint8Array) => appendBytes(file, chunk),
    }
    if (item.sessionId) {
      if (!item.machineId) return false
      const shareId = item.sourceShareId ?? item.id
      const encodedPath = item.path?.split('/').map(encodeURIComponent).join('/')
      const childPath = item.sourceShareId && encodedPath ? `/${encodedPath}` : ''
      await streamActiveCloudResource({
        machineID: item.machineId,
        resourceKind: 'share',
        resourceID: shareId,
        path: `/api/share/item/${encodeURIComponent(shareId)}/view${childPath}`,
        ...sink,
      })
      return true
    }
    if (!item.projectId || !item.path) return false
    const encodedPath = item.path.split('/').map(encodeURIComponent).join('/')
    await streamActiveCloudWorkspaceFile({
      projectID: item.projectId,
      path: item.path,
      requestPath: `/api/share/view/${encodedPath}`,
      query: `?project_id=${encodeURIComponent(item.projectId)}`,
      ...sink,
    })
    return true
  }

  const url = options?.viewUrl || item.url
  if (!url) return false
  const response = await fetch(url)
  if (!response.ok) return false
  if (response.body) {
    const reader = response.body.getReader()
    try {
      for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        if (value) await appendBytes(file, value)
      }
      return true
    } catch (error) {
      await reader.cancel().catch(() => {})
      throw error
    } finally {
      reader.releaseLock()
    }
  }
  await appendBytes(file, new Uint8Array(await response.arrayBuffer()))
  return true
}

async function saveLocalFile(sourceUri: string, name: string): Promise<boolean> {
  const source = NSURL.initString(sourceUri)
  const manager = FileManager.default
  if (!source?.path || !manager.fileExistsAtPath(source.path)) return false

  const panel = await NSSavePanel.init()
  await panel.setNameFieldStringValue(name)
  await panel.setCanCreateDirectories(true)
  const ok = await NSApplication_ModalResponse.OK
  if (await panel.runModal() !== ok) return false
  const destinationUri = await panel.url
  if (!destinationUri) return false
  const destination = NSURL.initString(destinationUri)
  if (!destination?.path) return false
  if (source.standardizingPath === destination.standardizingPath) return true

  const overwriteApproved = manager.fileExistsAtPath(destination.path)
  const directory = new File(destinationUri).parentDirectory
  const stagingUri = new File(directory, `.tm-save-${UUID.init()}`).uri
  try {
    manager.copyItemAtTo(sourceUri, stagingUri)
    if (overwriteApproved) manager.replaceItemAt(destinationUri, stagingUri)
    else manager.moveItemAtTo(stagingUri, destinationUri)
    return true
  } catch (error) {
    await One.FileSystem.delete(stagingUri).catch(() => {})
    throw error
  }
}

// the receiver can continue reading the file after the viewer closes (Finder, Services, or a drag).
export async function prepareSharedFile(item: ShareItem, uri?: string, content?: string) {
  const directory = new Directory(FileManager.default.temporaryDirectory, UUID.init())
  directory.create()
  try {
    const rawName = suggestedFileName(item)
    const stem = rawName.replace(/[\x00-\x1f]/g, '-').replace(/^\.+$/, 'download')
    const ext = shareFileExtension(item)
    const name = ext && !stem.includes('.') ? stem + '.' + ext : stem
    const file = directory.createFile(name, null)
    if (uri?.startsWith('blob:') || uri?.startsWith('data:')) {
      const response = await fetch(uri)
      await appendBytes(file, new Uint8Array(await response.arrayBuffer()))
    } else if (content !== undefined) await file.write(content)
    else if ((uri && !/^https?:\/\//i.test(uri)) || !await streamShareToTempFile(file, item, { viewUrl: uri })) {
      throw new Error('No shared file is available')
    }
    return file
  } catch (error) {
    await One.FileSystem.delete(directory.uri).catch(() => {})
    throw error
  }
}

export async function downloadOrShareItem(
  item: ShareItem,
  options?: { viewUrl?: string; localUri?: string }
): Promise<boolean> {
  if (item.kind === 'url') {
    const url = item.url || options?.viewUrl
    return url ? openExternalUrl(url) : false
  }

  const name = suggestedFileName(item)
  let temporary: InstanceType<typeof File> | undefined
  try {
    if (options?.localUri?.startsWith('file:')) return await saveLocalFile(options.localUri, name)

    temporary = await prepareSharedFile(item, options?.viewUrl)
    return await saveLocalFile(temporary.uri, name)
  } catch {
    return false
  } finally {
    if (temporary) await One.FileSystem.delete(temporary.parentDirectory.uri).catch(() => {})
  }
}

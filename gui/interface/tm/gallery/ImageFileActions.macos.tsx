import { style } from 'one'
import { Alert } from '~/interface/platform/alert'
import { prepareSharedFile } from '~/features/share/shareDownload.macos'
import { ImageFilePreview, QuickLookButton } from '../../../macos/native/SharedFileHost/SharedFile.swift'
import type { ImageFileActionProps } from './MediaGallery'

const container = style({ position: 'relative' })
const action = style({ position: 'absolute', top: 4, right: 4, width: 32, height: 24 })

export function ImageFileActions({ item, url, frame, children }: ImageFileActionProps) {
  async function look() {
    try {
      const ticket = await ImageFilePreview.begin()
      const uri = url.startsWith('file:') ? url : (await prepareSharedFile(item, url)).uri
      await ImageFilePreview.show(ticket, uri, item.title)
    } catch (error) {
      Alert.alert('Preview unavailable', error instanceof Error ? error.message : item.title)
    }
  }
  return (
    <div {...container} style={frame}>
      {children}
      <div {...action}>
        <QuickLookButton onPreview={look} style={{ width: 32, height: 24 }} />
      </div>
    </div>
  )
}

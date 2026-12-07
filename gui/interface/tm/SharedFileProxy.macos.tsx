import { useEffect, useState } from 'react'
import { prepareSharedFile } from '~/features/share/shareDownload.macos'
import { SharedFile } from '../../macos/native/SharedFileHost/SharedFile.swift'
import { useStableValue } from './mobile/useStableMenuActions'
import type { SharedFileProxyProps } from './ShareFileViewer'

export function SharedFileProxy({ item: share, content, uri, children }: SharedFileProxyProps) {
  const item = useStableValue(share)
  const [file, setFile] = useState<string>()
  useEffect(() => {
    let active = true
    setFile(undefined)
    if (item.kind === 'file' && uri?.startsWith('file:')) setFile(uri)
    else if (item.kind === 'file' && (uri || content !== undefined)) {
      void prepareSharedFile(item, uri, content).then((file) => {
        if (active) setFile(file.uri)
      }).catch(() => {})
    }
    return () => { active = false }
  }, [item, uri, content])
  return file
    ? <SharedFile uri={file} title={item.title} style={children ? { flex: 1, height: 28 } : { height: 28, flexShrink: 0 }} />
    : children
}

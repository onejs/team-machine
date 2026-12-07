/** @jsxImportSource react */
import type { VideoPlaybackHandle } from './videoPlayback'
import { forwardRef, memo, useImperativeHandle, useRef } from 'react'

export const VideoPreview = memo(forwardRef<VideoPlaybackHandle, {
  uri: string
  mimeType: string
  onError?: (message: string) => void
  onReady?: () => void
  onAspectRatio?: (ratio: number) => void
  cover?: boolean
}>(function VideoPreview({
  uri,
  onError,
  onReady,
  onAspectRatio,
  cover,
}, ref) {
  const player = useRef<HTMLVideoElement>(null)
  useImperativeHandle(ref, () => ({ getCurrentTime: () => player.current?.currentTime }), [])
  return (
    <video
      ref={player}
      src={uri}
      controls
      playsInline
      preload="metadata"
      style={{ width: '100%', height: '100%', background: '#000', objectFit: cover ? 'cover' : 'contain' }}
      onCanPlay={onReady}
      onLoadedMetadata={(event) => {
        const { videoWidth, videoHeight } = event.currentTarget
        if (videoWidth && videoHeight) onAspectRatio?.(videoWidth / videoHeight)
      }}
      onError={() => onError?.('The browser could not load this video')}
    />
  )
}))

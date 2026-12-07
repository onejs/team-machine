import { style } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { forwardRef, memo, useCallback, useImperativeHandle, useRef, useState } from 'react'
import { Play } from '~/interface/icons/lucide'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import type { VideoPlaybackHandle } from './videoPlayback'
import { column, cover, fill } from '~/interface/layout'

const videoFrame = style(column, fill, { position: 'relative' })

const videoSurface = { flex: 1, backgroundColor: '#000' }
const idleSurface = style(column, fill, { backgroundColor: '#000' })

const badgeLayer = style(column, cover, { justifyContent: 'center', alignItems: 'center', pointerEvents: 'none' })

const playBadge = style(column, {
  padding: 16,
  borderRadius: 999,
  backgroundColor: 'rgba(0,0,0,0.45)',
  pointerEvents: 'auto',
})

export const VideoPreview = memo(forwardRef<VideoPlaybackHandle, {
  uri: string
  mimeType: string
  onError?: (message: string) => void
  onReady?: () => void
  onAspectRatio?: (ratio: number) => void
  cover?: boolean
}>(function VideoPreview({ uri, mimeType, onError, onReady, onAspectRatio, cover }, ref) {
  const source = uri.startsWith('file:') ? 'cache' : 'remote'
  const [started, setStarted] = useState(false)
  const [revision, setRevision] = useState(0)
  const position = useRef(0)
  const duration = useRef(0)
  const lastState = useRef('')
  const reportedPlayback = useRef(false)
  const reportedError = useRef<string | undefined>(undefined)

  useImperativeHandle(ref, () => ({ getCurrentTime: () => position.current }), [])

  const handlePlay = useCallback(() => setRevision((value) => value + 1), [])

  // the system player builds an AVPlayerViewController on mount (100-500 ms on the
  // main thread), so it mounts when playback is asked for, not when a card shows.
  return (
    <div {...videoFrame}>
      {revision ? <iOS.VideoPlayer
        testID="shared-video-player"
        url={uri}
        contentFit={cover ? 'cover' : 'contain'}
        command={revision ? 'play' : undefined}
        commandRevision={revision}
        style={videoSurface}
        onVideoReady={(width, height) => {
          reportedError.current = undefined
          onReady?.()
          if (width > 0 && height > 0) onAspectRatio?.(width / height)
          recordDiagnosticEvent('video.metadata', { source, mimeType, duration: duration.current })
        }}
        onVideoError={(message) => {
          const next = message.trim()
          if (next && reportedError.current !== next) {
            reportedError.current = next
            onError?.(next)
          }
        }}
        onFirstFrame={() => {
          reportedError.current = undefined
          onReady?.()
          recordDiagnosticEvent('video.first_frame', {
            source,
            currentTime: position.current,
            duration: duration.current,
          })
        }}
        onPlaybackStatus={(state, positionMs, durationMs) => {
          position.current = positionMs / 1000
          duration.current = durationMs / 1000
          if (state !== lastState.current) {
            lastState.current = state
            recordDiagnosticEvent('video.status', { source, mimeType, status: state, duration: duration.current })
            if (state === 'playing') {
              setStarted(true)
              recordDiagnosticEvent('video.playing', { source, isPlaying: true, currentTime: position.current, duration: duration.current })
            } else if (state === 'ended') {
              recordDiagnosticEvent('video.ended', { source, duration: duration.current })
            }
          }
          if (!reportedPlayback.current && positionMs > 0) {
            reportedPlayback.current = true
            recordDiagnosticEvent('video.progress', { source, currentTime: position.current, duration: duration.current })
          }
        }}
      /> : <div {...idleSurface} />}
      {!started && (
        <div {...badgeLayer}>
          <UI.Button {...playBadge} aria-label="Play shared video" onClick={handlePlay}>
            <Play size={30} color="#fff" filled />
          </UI.Button>
        </div>
      )}
    </div>
  )
}))


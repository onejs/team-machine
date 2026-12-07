// web voice capture: getUserMedia + MediaRecorder -> a Blob the daemon transcribes.
import type { VoiceCapture } from './voiceCaptureTypes'

export function createVoiceCapture(): VoiceCapture | null {
  let recorder: MediaRecorder | null = null
  let stream: MediaStream | null = null
  let chunks: BlobPart[] = []

  function stopTracks() {
    stream?.getTracks().forEach((track) => track.stop())
    stream = null
  }

  return {
    isAvailable() {
      return (
        typeof navigator !== 'undefined' &&
        !!navigator.mediaDevices?.getUserMedia &&
        typeof MediaRecorder !== 'undefined'
      )
    },
    async start() {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true })
      chunks = []
      const mimeType = MediaRecorder.isTypeSupported?.('audio/webm') ? 'audio/webm' : ''
      recorder = new MediaRecorder(stream, mimeType ? { mimeType } : undefined)
      recorder.ondataavailable = (event) => {
        if (event.data.size) chunks.push(event.data)
      }
      recorder.start()
    },
    async stop() {
      const active = recorder
      if (!active) return null
      const audio = await new Promise<Blob>((resolve) => {
        active.onstop = () => resolve(new Blob(chunks, { type: active.mimeType || 'audio/webm' }))
        if (active.state === 'recording') active.stop()
        else resolve(new Blob(chunks, { type: active.mimeType || 'audio/webm' }))
      })
      recorder = null
      stopTracks()
      return audio.size ? audio : null
    },
    cancel() {
      if (recorder?.state === 'recording') {
        recorder.onstop = null
        recorder.stop()
      }
      recorder = null
      chunks = []
      stopTracks()
    },
  }
}

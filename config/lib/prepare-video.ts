import { spawnSync } from 'node:child_process'
import { join, parse } from 'node:path'

type VideoInput = { input: string; mimeType: string; outputDir: string }

export default function prepareShareVideo({ input, mimeType, outputDir }: VideoInput) {
  if (mimeType !== 'video/webm' && mimeType !== 'video/quicktime') return null

  const name = `${parse(input).name}.mp4`
  const encoder = spawnSync('ffmpeg', [
    '-nostdin', '-v', 'error', '-protocol_whitelist', 'file', '-i', input,
    '-map', '0:v:0', '-map', '0:a:0?', '-c:v', 'libx264', '-preset', 'fast', '-crf', '18',
    '-vf', 'pad=ceil(iw/2)*2:ceil(ih/2)*2', '-pix_fmt', 'yuv420p', '-threads', '2',
    '-c:a', 'aac', '-movflags', '+faststart', join(outputDir, name),
  ], { encoding: 'utf8', stdio: ['ignore', 'ignore', 'pipe'] })
  if ((encoder.error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') {
    throw new Error('Install ffmpeg to convert this video to MP4 for sharing.')
  }
  if (encoder.status !== 0) {
    throw new Error(encoder.stderr?.trim() || encoder.error?.message || 'Could not convert the video to MP4.')
  }
  return name
}

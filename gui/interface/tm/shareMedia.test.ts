import { shareIsCode, shareIsDiff, shareIsImage, shareIsText, shareIsVideo, shareMimeType } from './shareMedia'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

const legacyMp4 = { mimeType: 'application/octet-stream', path: '/tmp/demo.MP4', title: 'demo' }
assert(shareIsVideo(legacyMp4), 'MP4 extension fallback did not classify a legacy share as video')
assert(shareMimeType(legacyMp4) === 'video/mp4', 'MP4 extension fallback did not recover the playable MIME')

const legacyPng = { mimeType: 'application/octet-stream', path: '/tmp/frame.png', title: 'frame' }
assert(shareIsImage(legacyPng), 'image extension fallback did not classify a legacy share as an image')

const markdown = { mimeType: 'text/markdown', path: '/tmp/readme.md', title: 'README' }
assert(shareIsText(markdown), 'markdown MIME did not remain text-previewable')
assert(!shareIsVideo(markdown), 'markdown was misclassified as video')

const plainTxt = { mimeType: 'text/plain', path: '/tmp/canvas-add-remove-progress-2.txt', title: 'Canvas add and remove progress' }
assert(shareIsText(plainTxt), 'plain txt should remain text-previewable')
assert(!shareIsCode(plainTxt), 'plain prose txt must not render as monospace code')

const logTxt = { mimeType: 'text/plain', path: '/tmp/build.log', title: 'build.log' }
assert(shareIsCode(logTxt), 'log files must remain monospace code')

const jsonShare = { mimeType: 'application/json', path: '/tmp/data.json', title: 'data' }
assert(shareIsCode(jsonShare), 'json shares must remain monospace code')

const legacyHtml = { mimeType: 'application/octet-stream', path: 'index.html', title: 'index.html' }
assert(shareMimeType(legacyHtml) === 'text/html', 'HTML extension fallback did not recover text/html')
assert(shareIsText(legacyHtml), 'HTML was not classified as text')

const legacyHtm = { mimeType: '', path: 'nested/doc.HTM', title: 'doc' }
assert(shareMimeType(legacyHtm) === 'text/html', 'HTM extension fallback did not recover text/html')

const diffShare = { mimeType: 'text/plain', path: '/tmp/changes.diff', title: 'changes.diff' }
assert(shareIsText(diffShare), 'diff files should remain text-previewable')
assert(shareIsCode(diffShare), 'diff files should remain code-previewable')
assert(shareIsDiff(diffShare), 'diff files should classify as diff')

console.log('SHARE_MEDIA_PASS')

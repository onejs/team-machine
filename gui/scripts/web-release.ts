#!/usr/bin/env bun

import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, relative, resolve, sep } from 'node:path'
import { teamMachineZeroSchemaFingerprint } from '../features/tm/zeroSchemaFingerprint'
import {
  contentAddressedWebObjectKey,
  contentTypeForPath,
  createCurrentWebRelease,
  isSecretOrForbiddenReleasePath,
  type CurrentWebRelease,
  type WebReleaseAsset,
  type WebReleaseManifest,
} from '../server/src/web-release'

const PROJECT_ROOT = resolve(import.meta.dirname, '..')
const BUCKET = process.env.WEB_RELEASE_R2_BUCKET || 'agentbus-web-releases'
const SOURCE_SHA = process.env.TM_WEB_SOURCE_SHA || git(['rev-parse', 'HEAD'])
const BUILD_ID = process.env.TM_WEB_BUILD_ID || `web-${SOURCE_SHA}`
const SCHEMA_COMPATIBILITY = process.env.TM_WEB_SCHEMA_COMPATIBILITY || 'team-machine-zero-v1'
const upload = process.argv.includes('--upload')

if (!/^[0-9a-f]{7,64}$/i.test(SOURCE_SHA)) throw new Error('TM_WEB_SOURCE_SHA must be a git SHA')

type LocalAsset = {
  pathname: string
  filename: string
  bytes: Uint8Array
  sha256: string
  contentType: string
  key: string
  compressed?: { br?: string; gzip?: string }
}

const releaseRoot = await mkdtemp(join(tmpdir(), 'team-machine-web-release-'))
try {
  execFileSync(process.execPath, ['run', 'build', '--outdir', releaseRoot], {
    cwd: PROJECT_ROOT,
    stdio: ['ignore', 2, 2],
  })
  const clientRoot = join(releaseRoot, 'assets')
  const localAssets = await collectAssets(clientRoot)
  if (!localAssets.some((asset) => asset.pathname === '/index.html')) {
    throw new Error(`web build is missing ${clientRoot}/__one/spa.html`)
  }

  const manifest: WebReleaseManifest = {
    version: 1,
    kind: 'team-machine-web-release',
    releaseID: BUILD_ID,
    buildID: BUILD_ID,
    sourceSHA: SOURCE_SHA,
    createdAt: new Date().toISOString(),
    entrypoint: '/index.html',
    schema: {
      fingerprint: teamMachineZeroSchemaFingerprint,
      compatibility: SCHEMA_COMPATIBILITY,
    },
    assets: localAssets.map(({ pathname, sha256, bytes, contentType, key, compressed }) => ({
      path: pathname,
      key,
      sha256,
      bytes: bytes.byteLength,
      contentType,
      ...(compressed ? { compressed } : {}),
    })),
  }

  console.log(JSON.stringify({ manifest, upload, bucket: BUCKET }, null, 2))

  if (upload) {
    for (const asset of localAssets) {
      await putObject(asset.key, asset.filename, asset.contentType)
      if (asset.compressed?.br) await putObject(asset.compressed.br, `${asset.filename}.br`, asset.contentType, 'br')
      if (asset.compressed?.gzip) await putObject(asset.compressed.gzip, `${asset.filename}.gz`, asset.contentType, 'gzip')
    }

    const manifestFile = join(releaseRoot, 'manifest.json')
    await writeFile(manifestFile, JSON.stringify(manifest))
    const manifestKey = `releases/${BUILD_ID}/manifest.json`
    await putObject(manifestKey, manifestFile, 'application/json; charset=utf-8')

    // This is intentionally the last write. R2 object replacement is atomic;
    // readers therefore retain the previous complete release until this pointer
    // names the newly uploaded manifest.
    const current: CurrentWebRelease = createCurrentWebRelease({
      releaseID: BUILD_ID,
      buildID: BUILD_ID,
      sourceSHA: SOURCE_SHA,
      manifestKey,
      promotedAt: new Date().toISOString(),
    })
    const currentFile = join(releaseRoot, 'current.json')
    await writeFile(currentFile, JSON.stringify(current))
    await putObject('releases/current.json', currentFile, 'application/json; charset=utf-8')
    console.log(`promoted web release ${BUILD_ID}`)
  }
} finally {
  await rm(releaseRoot, { recursive: true, force: true })
}

async function collectAssets(root: string): Promise<LocalAsset[]> {
  const paths = await walk(root)
  // the build writes <file>.br and <file>.gz beside each file worth compressing
  const files = new Set(paths)
  const encodedSiblings = new Set(paths.filter((path) => /\.(?:br|gz)$/.test(path) && files.has(path.slice(0, -3))))
  const assets: LocalAsset[] = []
  for (const filename of paths) {
    const path = `/${relative(root, filename).split(sep).join('/')}`
    const pathname = path === '/__one/spa.html' ? '/index.html' : path
    if (isSecretOrForbiddenReleasePath(pathname)) {
      throw new Error(`refusing to publish forbidden web release path: ${pathname}`)
    }
    if (pathname.endsWith('.map') || encodedSiblings.has(filename)) continue
    const bytes = await readFile(filename)
    const sha256 = createHash('sha256').update(bytes).digest('hex')
    const contentType = contentTypeForPath(pathname)
    const key = contentAddressedWebObjectKey(BUILD_ID, pathname, sha256)
    const compressed = files.has(`${filename}.br`)
      ? {
          br: contentAddressedWebObjectKey(BUILD_ID, pathname, sha256, 'br'),
          gzip: contentAddressedWebObjectKey(BUILD_ID, pathname, sha256, 'gzip'),
        }
      : undefined
    assets.push({ pathname, filename, bytes, sha256, contentType, key, compressed })
  }
  return assets.sort((left, right) => left.pathname.localeCompare(right.pathname))
}

async function walk(directory: string): Promise<string[]> {
  const entries = await readdir(directory, { withFileTypes: true })
  const files: string[] = []
  for (const entry of entries) {
    const filename = join(directory, entry.name)
    if (entry.isDirectory()) files.push(...(await walk(filename)))
    else if (entry.isFile()) files.push(filename)
  }
  return files
}

async function putObject(key: string, filename: string, contentType: string, contentEncoding?: 'br' | 'gzip') {
  const args = [
    'tools/node_modules/wrangler/bin/wrangler.js',
    'r2',
    'object',
    'put',
    `${BUCKET}/${key}`,
    '--file',
    filename,
    '--remote',
    '--content-type',
    contentType,
  ]
  if (contentEncoding) args.push('--content-encoding', contentEncoding)
  execFileSync('bun', args, { cwd: PROJECT_ROOT, stdio: 'inherit' })
}

function git(args: string[]): string {
  return execFileSync('git', args, { cwd: PROJECT_ROOT, encoding: 'utf8' }).trim()
}

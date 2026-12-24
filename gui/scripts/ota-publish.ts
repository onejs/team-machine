#!/usr/bin/env bun
import { execFileSync } from 'node:child_process'
import { createHash, createHmac, createPublicKey, generateKeyPairSync, verify } from 'node:crypto'
import { mkdtempSync, readFileSync, readdirSync, rmSync, unlinkSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { nativeUpdates } from '../native-updates.ts'
import { bootPhoneSimulator } from './ios-v3-boot-smoke.ts'
import { ensureGuiNativeInstall } from './ensure-gui-native-install.ts'
import { buildReleaseNotesEnvironment, computeReleaseNotes } from './ota-release-notes.ts'

const PLATFORM = 'ios'
const BUCKET = process.env.OTA_R2_BUCKET || 'team-machine-ota'
const PREFIX = process.env.OTA_R2_PREFIX || 'agentbus-ota'
const WORKER = nativeUpdates.url
const PROJECT_ROOT = join(import.meta.dirname, '..')
const APP_VERSION = readFileSync(join(PROJECT_ROOT, 'app.config.ts'), 'utf8').match(/const version = '([^']+)'/)[1]
const framework = resolve(process.env.ONE_V3_ROOT ?? join(homedir(), 'contrast'))
const git = (args: string[]) => execFileSync('git', args, { cwd: PROJECT_ROOT, encoding: 'utf8' }).trim()

export async function publishOTA({
  upload,
  installed,
  credentialPath = process.env.OTA_CREDENTIALS_FILE ?? join(homedir(), '.team-machine/ota.env'),
  beforePublish,
  sourceCommit,
}: {
  upload: boolean
  installed?: { nativeSurface: string; runtimeVersion: string; publicKey: string; simulatorApp?: string }
  credentialPath?: string
  beforePublish?: () => Promise<void>
  sourceCommit?: string
}) {
  const GIT_SHA = git(['rev-parse', 'HEAD'])
  if (upload && git(['status', '--porcelain', '--untracked-files=no', '--', '.'])) {
    throw new Error('refusing to publish OTA with tracked gui changes')
  }

  const signingKeyPath = process.env.ONE_UPDATES_SIGNING_KEY
  const credentialFile = Bun.file(credentialPath)
  const credentials = upload && await credentialFile.exists() ? await credentialFile.text() : ''
  const credential = (name: string) => process.env[name] || credentials.match(new RegExp(`^${name}=([^\n]+)`, 'm'))?.[1]?.trim()
  const R2_ACCOUNT_ID = credential('CLOUDFLARE_ACCOUNT_ID')
  const R2_ACCESS_KEY = credential('R2_ACCESS_KEY')
  const R2_SECRET_KEY = credential('R2_SECRET_KEY')
  if (upload && (!signingKeyPath || !R2_ACCOUNT_ID || !R2_ACCESS_KEY || !R2_SECRET_KEY)) {
    throw new Error('OTA upload requires ONE_UPDATES_SIGNING_KEY and R2 credentials (R2_ACCESS_KEY, R2_SECRET_KEY, CLOUDFLARE_ACCOUNT_ID)')
  }

  Object.assign(process.env, buildReleaseNotesEnvironment(git, GIT_SHA))
  ensureGuiNativeInstall(PROJECT_ROOT)
  const direct = process.env.TM_IOS_DIRECT_INSTALL === '1'
  // background scripts are named by their path from gui/, so an update built from another folder cannot start them.
  if (upload && !direct && relative(PROJECT_ROOT, framework) !== '../one-v3') {
    throw new Error('ONE_V3_ROOT must be one-v3/ in this repository, where the App Store app is built')
  }
  if (upload) {
    const { assertNativeSurfaceMatchesRuntime, nativeSurface } = await import('./native-surface.ts')
    if (direct) {
      const { fingerprint } = await nativeSurface()
      if (fingerprint !== installed?.nativeSurface) {
        throw new Error('direct OTA native surface differs from the installed app')
      }
    } else {
      await assertNativeSurfaceMatchesRuntime()
    }
  }

  const { publishUpdate } = await import(
    pathToFileURL(join(framework, 'packages/one-v3/src/updates/publishUpdate.ts')).href
  )
  const work = mkdtempSync(join(tmpdir(), 'team-machine-ota-'))
  const out = join(work, 'update')
  const signingKey = (upload && signingKeyPath) || join(work, 'signing-key.pem')
  if (!upload) {
    const { privateKey, publicKey } = generateKeyPairSync('ed25519')
    writeFileSync(join(work, 'public-key.pem'), publicKey.export({ type: 'spki', format: 'pem' }))
    writeFileSync(signingKey, privateKey.export({ type: 'pkcs8', format: 'pem' }), { mode: 0o600 })
  }

  // SigV4 upload to R2 S3-compatible endpoint
  async function r2Put(objectKey: string, fileBytes: Buffer, contentType: string, cacheControl?: string, contentEncoding?: string) {
    if (!R2_ACCOUNT_ID || !R2_ACCESS_KEY || !R2_SECRET_KEY) {
      throw new Error('R2 credentials required: R2_ACCESS_KEY, R2_SECRET_KEY, CLOUDFLARE_ACCOUNT_ID')
    }
    const endpoint = `https://${R2_ACCOUNT_ID}.r2.cloudflarestorage.com`
    const region = 'auto'
    const service = 's3'
    const host = `${R2_ACCOUNT_ID}.r2.cloudflarestorage.com`
    const now = new Date()
    const amzDate = now.toISOString().replace(/[:-]/g, '').replace(/\.\d{3}/, '')
    const dateStamp = amzDate.slice(0, 8)

    const sha256 = (data: string | Buffer) => createHash('sha256').update(data).digest('hex')
    const hmac = (key: string | Buffer, data: string) => createHmac('sha256', key).update(data).digest()

    const payloadHash = sha256(fileBytes)
    const canonicalHeaders = `${cacheControl ? `cache-control:${cacheControl}\n` : ''}${contentEncoding ? `content-encoding:${contentEncoding}\n` : ''}content-type:${contentType}\nhost:${host}\nx-amz-content-sha256:${payloadHash}\nx-amz-date:${amzDate}\n`
    const signedHeaders = `${cacheControl ? 'cache-control;' : ''}${contentEncoding ? 'content-encoding;' : ''}content-type;host;x-amz-content-sha256;x-amz-date`
    const canonicalUri = `/${BUCKET}/${objectKey}`
      .split('/')
      .map((part) => encodeURIComponent(part).replace(/[!'()*]/g, (char) =>
        `%${char.charCodeAt(0).toString(16).toUpperCase()}`,
      ))
      .join('/')
    const canonicalRequest = ['PUT', canonicalUri, '', canonicalHeaders, signedHeaders, payloadHash].join('\n')

    const credScope = `${dateStamp}/${region}/${service}/aws4_request`
    const strToSign = `AWS4-HMAC-SHA256\n${amzDate}\n${credScope}\n${sha256(canonicalRequest)}`

    const sigKey = hmac(hmac(hmac(hmac(`AWS4${R2_SECRET_KEY}`, dateStamp), region), service), 'aws4_request')
    const sig = createHmac('sha256', sigKey).update(strToSign).digest('hex')
    const auth = `AWS4-HMAC-SHA256 Credential=${R2_ACCESS_KEY}/${credScope}, SignedHeaders=${signedHeaders}, Signature=${sig}`

    const res = await fetch(`${endpoint}${canonicalUri}`, {
      method: 'PUT',
      signal: AbortSignal.timeout(30_000),
      headers: {
        'content-type': contentType,
        ...(cacheControl ? { 'cache-control': cacheControl } : {}),
        ...(contentEncoding ? { 'content-encoding': contentEncoding } : {}),
        host,
        'x-amz-content-sha256': payloadHash,
        'x-amz-date': amzDate,
        authorization: auth,
      },
      body: fileBytes,
    })
    if (!res.ok) {
      const text = await res.text()
      throw new Error(`R2 upload failed ${res.status}: ${text}`)
    }
  }


  const guard = upload ? Bun.spawn(
    [process.execPath, '--no-env-file', join(PROJECT_ROOT, 'scripts/test-phone-chat.ts')],
    { cwd: PROJECT_ROOT, env: { ...process.env, ONE_V3_ROOT: framework }, stdio: ['ignore', 'inherit', 'inherit'] },
  ) : undefined
  try {
    const manifest = await publishUpdate({
      target: 'ios', root: PROJECT_ROOT, out, signingKey, metadata: { gitCommit: GIT_SHA, ...(sourceCommit ? { sourceGitCommit: sourceCommit } : {}) },
    })
    if (!upload) {
      console.log('[ota] build-only; artifacts in', work)
      return
    }
    if (direct) {
      if (!installed?.simulatorApp) throw new Error('Direct OTA needs a simulator build from the installed sources')
      const { ios } = (await import('../app.config.ts')).default
      if (manifest.runtimeVersion !== installed?.runtimeVersion || manifest.bundleIdentifier !== ios.bundleId) {
        throw new Error('generated OTA does not target the direct-install app')
      }
    }
    const runtimeVersion = manifest.runtimeVersion
    const prefix = `${PREFIX}/${PLATFORM}/${runtimeVersion}`
    const manifestUrl = `${WORKER}/${PLATFORM}/${runtimeVersion}/manifest.json`
    const manifestBytes = readFileSync(join(out, 'manifest.json'))
    const signaturePath = `assets/${createHash('sha256').update(manifestBytes).digest('base64url')}.sig`
    const signature = readFileSync(join(out, signaturePath))
    if (installed && !verify(null, manifestBytes, createPublicKey({
      key: { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(installed.publicKey, 'base64').toString('base64url') },
      format: 'jwk',
    }), signature)) {
      throw new Error('OTA signing key does not match the installed app')
    }
    if (guard && await guard.exited !== 0) throw new Error('phone chat guard failed')
    const publicKey = installed?.publicKey ?? createPublicKey(readFileSync(signingKey)).export({ format: 'jwk' }).x
    if (!publicKey) throw new Error('OTA signing key has no public key')
    await bootPhoneSimulator({
      simulatorApp: installed?.simulatorApp,
      id: manifest.id,
      bundleIdentifier: manifest.bundleIdentifier,
      runtimeVersion,
      publicKey: installed?.publicKey ?? Buffer.from(publicKey, 'base64url').toString('base64'),
      manifest: manifestBytes,
      signature,
      source: readFileSync(join(out, manifest.launchAsset.url)),
      assets: manifest.assets.map((asset) => ({ path: asset.path, bytes: readFileSync(join(out, asset.url)) })),
    })
    const previousResponse = await fetch(manifestUrl, { signal: AbortSignal.timeout(30_000) })
    if (!previousResponse.ok && previousResponse.status !== 404) {
      throw new Error(`previous manifest fetch failed ${previousResponse.status}`)
    }
    const previousGitCommit = previousResponse.ok
      ? (await previousResponse.json()).metadata.gitCommit ?? null
      : null
    // content-addressed files and notes go first, then the manifest makes them visible.
    for (const file of readdirSync(join(out, 'assets'))) {
      await r2Put(`${prefix}/assets/${file}`,
        readFileSync(join(out, 'assets', file)), 'application/octet-stream', 'public, max-age=31536000, immutable')
    }
    if (previousGitCommit !== GIT_SHA) {
      const releaseNotes = computeReleaseNotes({
        git, gitSha: GIT_SHA, runtimeVersion, previousGitCommit,
        publishedAt: manifest.createdAt, appVersion: APP_VERSION,
      })
      await r2Put(`${prefix}/notes-${GIT_SHA}.json`,
        Buffer.from(JSON.stringify(releaseNotes)), 'application/json')
    }
    await beforePublish?.()
    await r2Put(`${prefix}/manifest.json`, manifestBytes, 'application/json', 'no-cache')
    const published = await fetch(manifestUrl, { signal: AbortSignal.timeout(30_000) })
    if (!published.ok || (await published.json()).id !== manifest.id) {
      throw new Error('published manifest does not match the update')
    }
    const bundle = await fetch(new URL(manifest.launchAsset.url, manifestUrl), { signal: AbortSignal.timeout(30_000) })
    if (!bundle.ok || createHash('sha256').update(Buffer.from(await bundle.arrayBuffer())).digest('base64url') !== manifest.launchAsset.hash) {
      throw new Error('published bundle does not match its hash')
    }
    console.log(`[ota] published ${manifest.id} for runtime ${runtimeVersion}`)
    return manifest
  } finally {
    await guard?.exited
    if (upload) rmSync(work, { recursive: true, force: true })
    else unlinkSync(signingKey)
  }
}

if (import.meta.main) {
  await (await import(pathToFileURL(join(framework, 'scripts/ops/one-v3-release/host-bun.ts')).href)).enterOneBun()
  await publishOTA({ upload: process.argv.includes('--upload') })
}

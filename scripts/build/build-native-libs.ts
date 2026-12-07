#!/usr/bin/env bun
// Rebuild and publish prebuilt libghostty-vt and fx-core static archives on demand.
// Normal Cargo builds read vendor/native-libs.tsv and never require Zig.
//
// Usage:
//   bun scripts/build/build-native-libs.ts [--tag native-libs-v1] [--repo owner/repo] [--upload]
import { createHash } from 'node:crypto'
import { copyFileSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { execFileSync } from 'node:child_process'

const root = resolve(import.meta.dirname, '../..')
const manifestPath = join(root, 'vendor/native-libs.tsv')
const args = process.argv.slice(2)
const opt = (name: string, fallback: string) => {
  const idx = args.indexOf(`--${name}`)
  return idx >= 0 && args[idx + 1] ? args[idx + 1] : fallback
}
const tag = opt('tag', 'native-libs-v1')
const repositories = new Set(readFileSync(manifestPath, 'utf8').split('\n')
  .filter((line) => line && !line.startsWith('#'))
  .map((line) => line.split('\t')[2])
  .filter((value): value is string => !!value))
const repo = opt('repo', repositories.size === 1 ? [...repositories][0]! : '')
if (!repo) throw new Error('specify --repo when native-libs.tsv does not name one repository')
const upload = args.includes('--upload')

const hostTarget = execFileSync('rustc', ['-vV'], { encoding: 'utf8' })
  .split('\n')
  .find((line) => line.startsWith('host: '))
  ?.slice('host: '.length)
  .trim()
if (!hostTarget) throw new Error('could not detect rustc host target')

// each library's upstream repository, commit and local patches are recorded once, in its VENDOR.md and patches/.
const libs = [
  { lib: 'ghostty-vt', dir: 'libghostty-vt' },
  { lib: 'fx-core', dir: 'fx-core' },
].map(({ lib, dir }) => {
  const vendor = readFileSync(join(root, 'vendor', dir, 'VENDOR.md'), 'utf8')
  const upstream = vendor.match(/Upstream repository: `([^`]+)`/)?.[1]
  const commit = vendor.match(/Upstream commit: `([0-9a-f]{40})`/)?.[1]
  if (!upstream || !commit) throw new Error(`vendor/${dir}/VENDOR.md must name the upstream repository and full commit`)
  const patches = readdirSync(join(root, 'vendor', dir, 'patches'))
    .filter((name) => name.endsWith('.patch'))
    .sort()
    .map((name) => join(root, 'vendor', dir, 'patches', name))
  return { lib, source: join(root, 'vendor', dir, 'source'), upstream, commit, patches }
})

const work = mkdtempSync(join(tmpdir(), 'tm-native-libs-'))
try {
  // build.rs compiles vendor/<lib>/source; fetch the pinned upstream there and apply the local patches.
  for (const { source, upstream, commit, patches } of libs) {
    rmSync(source, { recursive: true, force: true })
    execFileSync('git', ['init', '-q', source])
    execFileSync('git', ['-C', source, 'fetch', '-q', '--depth', '1', upstream, commit], { stdio: 'inherit' })
    execFileSync('git', ['-C', source, 'checkout', '-q', '--detach', 'FETCH_HEAD'])
    for (const patch of patches) execFileSync('git', ['-C', source, 'apply', patch], { stdio: 'inherit' })
  }
  // Force build.rs to compile both static archives from source with Zig into our temp cache dir.
  execFileSync('cargo', ['check', '--lib'], {
    cwd: root,
    stdio: 'inherit',
    env: {
      ...process.env,
      TM_NATIVE_FORCE_BUILD: '1',
      TM_ZIG_ARTIFACT_CACHE_DIR: work,
    },
  })

  const findArchive = (lib: string) => {
    const dir = join(work, 'v2', lib)
    const files = execFileSync('ls', ['-t', dir], { encoding: 'utf8' })
      .split('\n')
      .map((s) => s.trim())
      .filter((s) => s.endsWith('.a'))
    if (!files.length) throw new Error(`no built archive found under ${dir}`)
    return join(dir, files[0])
  }

  const lines = readFileSync(manifestPath, 'utf8').split('\n')
  const updated = new Map<string, string>()
  const gzAssets: string[] = []

  for (const { lib, commit } of libs) {
    const rev = commit.slice(0, 8)
    const src = findArchive(lib)
    const bytes = readFileSync(src)
    const sha256 = createHash('sha256').update(bytes).digest('hex')
    const asset = `${lib}-${rev}-${hostTarget}.a.gz`
    const rawCopy = join(work, `${lib}-${rev}-${hostTarget}.a`)
    const gzPath = join(work, asset)
    copyFileSync(src, rawCopy)
    writeFileSync(gzPath, execFileSync('gzip', ['-9', '-c', rawCopy]))
    gzAssets.push(gzPath)
    updated.set(`${lib}\t${hostTarget}`, [lib, hostTarget, repo, tag, asset, sha256].join('\t'))
    console.log(`${lib} (${hostTarget}): ${sha256} -> ${asset}`)
  }

  if (upload) {
    execFileSync('gh', ['release', 'upload', tag, ...gzAssets, '-R', repo, '--clobber'], {
      stdio: 'inherit',
    })
  }

  const seen = new Set<string>()
  const outLines = lines.map((line) => {
    const cols = line.split('\t')
    const key = cols.length >= 2 ? `${cols[0]}\t${cols[1]}` : ''
    if (updated.has(key)) {
      seen.add(key)
      return updated.get(key)!
    }
    return line
  })
  for (const [key, row] of updated) {
    if (!seen.has(key)) outLines.push(row)
  }
  writeFileSync(manifestPath, `${outLines.filter((l, i, arr) => i < arr.length - 1 || l !== '').join('\n')}\n`)
  console.log(`updated ${manifestPath}`)
} finally {
  rmSync(work, { recursive: true, force: true })
  for (const { source } of libs) rmSync(source, { recursive: true, force: true })
}

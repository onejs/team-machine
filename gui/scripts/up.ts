#!/usr/bin/env bun
// `up` — upgrade pinned packages by name / glob / named set, optionally to a tag.
// A self-contained port of takeout's `tko up` (packages/scripts/src/up.ts) for this
// single-package app: no monorepo walk, no tko/cmd/@clack dependency.
//
//   bun run up tamagui --canary        # bump the `tamagui` upgradeSet to @canary
//   bun run up one --canary            # bump one + vxrn + @vxrn/*
//   bun run up "@tamagui/*" tamagui    # raw patterns, latest
//   bun run up tamagui --tag 2.1.0-1780670002714   # pin an exact published version
//   bun run up tamagui --canary --dry  # preview resolved versions, no write/install
//
// Named sets live under `upgradeSets` in package.json. Tagged upgrades (canary/rc/
// explicit --tag) pin the EXACT version (no ^), matching how the snapshot deps here
// are pinned; untagged keeps the existing prefix (^, ~, …). `workspace:`/`file:`
// deps are skipped.
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'

// run a command, returning trimmed stdout (throws on non-zero exit)
const capture = (cmd: string, cmdArgs: string[]) =>
  execFileSync(cmd, cmdArgs, { encoding: 'utf-8' }).trim()

const argv = process.argv.slice(2)
let globalTag: string | undefined
let dry = false
const patterns: string[] = []
for (let i = 0; i < argv.length; i++) {
  const a = argv[i]
  if (a === '--tag') globalTag = argv[++i]
  else if (a === '--canary') globalTag = 'canary'
  else if (a === '--rc') globalTag = 'rc'
  else if (a === '--latest') globalTag = 'latest'
  else if (a === '--dry' || a === '--dry-run') dry = true
  else if (a === '-h' || a === '--help') patterns.length = 0
  else patterns.push(a)
}

const rootDir = process.cwd()
const pkgPath = path.join(rootDir, 'package.json')
const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf-8'))
const upgradeSets: Record<string, string[]> = pkg.upgradeSets || {}

const resolvedPatterns: string[] = []
for (const p of patterns) {
  if (p in upgradeSets) resolvedPatterns.push(...upgradeSets[p]!)
  else resolvedPatterns.push(p)
}

if (resolvedPatterns.length === 0) {
  const sets = Object.keys(upgradeSets)
  console.info('Usage: bun run up <set|pattern> [...] [--canary|--rc|--tag <tag>] [--dry]')
  if (sets.length) console.info(`\nUpgrade sets: ${sets.join(', ')}`)
  console.info('\nExamples:')
  console.info('  bun run up tamagui --canary')
  console.info('  bun run up one --canary')
  console.info('  bun run up "@tamagui/*" tamagui --tag 2.1.0-1780670002714')
  process.exit(resolvedPatterns.length === 0 && patterns.length === 0 ? 0 : 1)
}

const DEP_KEYS = ['dependencies', 'devDependencies', 'peerDependencies', 'optionalDependencies'] as const
type DepKey = (typeof DEP_KEYS)[number]

const matches = (name: string, pat: string) =>
  pat.includes('*') ? new RegExp(`^${pat.replace(/\*/g, '.*')}$`).test(name) : name === pat

const isLocal = (ver: unknown) =>
  typeof ver === 'string' && (ver.startsWith('workspace:') || ver.startsWith('file:') || ver.startsWith('link:'))

// collect deps (across all dep buckets) that match the requested patterns
const matching = new Set<string>()
for (const key of DEP_KEYS) {
  const deps = pkg[key] as Record<string, string> | undefined
  if (!deps) continue
  for (const [name, ver] of Object.entries(deps)) {
    if (isLocal(ver)) continue
    if (resolvedPatterns.some((p) => matches(name, p))) matching.add(name)
  }
}

if (matching.size === 0) {
  console.info(`No dependencies match: ${resolvedPatterns.join(', ')}`)
  process.exit(0)
}

const tag = globalTag || 'latest'
console.info(`\n🔍 Resolving ${matching.size} package(s) @${tag}…`)
const versionMap = new Map<string, string>()
await Promise.all(
  [...matching].map(async (name) => {
    try {
      const out = capture('npm', ['view', `${name}@${tag}`, 'version'])
      // `npm view pkg@tag version` prints a single version; a range can print many
      // lines (`pkg@1.0.0 '1.0.0'`) — take the last and unquote.
      const version = (out.split('\n').pop() || '').replace(/^.*'(.+)'.*$/, '$1').trim() || out
      if (version) {
        versionMap.set(name, version)
        console.info(`  ✓ ${name} → ${version}`)
      }
    } catch {
      console.info(`  ⊘ ${name}@${tag} not found, skipping`)
    }
  }),
)

if (versionMap.size === 0) {
  console.info('\n⚠️  Nothing to update.')
  process.exit(0)
}

let updated = 0
for (const key of DEP_KEYS) {
  const deps = pkg[key as DepKey] as Record<string, string> | undefined
  if (!deps) continue
  for (const name of Object.keys(deps)) {
    const next = versionMap.get(name)
    if (!next || isLocal(deps[name])) continue
    const cur = deps[name]!
    if (globalTag) {
      deps[name] = next // tagged → exact pin (no prefix)
    } else if (cur === '*') {
      deps[name] = `^${next}`
    } else {
      const prefix = cur.match(/^([^\d]*)/)?.[1] ?? ''
      deps[name] = `${prefix}${next}`
    }
    updated++
  }
}

if (dry) {
  console.info(`\n🧪 --dry: would update ${updated} version(s); no write/install.`)
  process.exit(0)
}

fs.writeFileSync(pkgPath, JSON.stringify(pkg, null, 2) + '\n')
console.info(`\n📦 Updated ${updated} version(s) in package.json`)

console.info(`\n⚙️  bun install…`)
// inherit stdout for the summary, pipe stderr so a cache-miss failure is catchable
// (bun prints "No version matching" there) and the retry path below can fire
const bunInstall = () => execFileSync('bun', ['install'], { cwd: rootDir, stdio: ['inherit', 'inherit', 'pipe'] })
try {
  bunInstall()
} catch (error: unknown) {
  const stderr = (error as { stderr?: { toString(): string }; message?: string })?.stderr?.toString() ?? (error as Error)?.message ?? ''
  if (/No version matching|failed to resolve/.test(stderr)) {
    console.info('⚠️  Version not in cache, clearing + retrying…')
    execFileSync('bun', ['pm', 'cache', 'rm'], { stdio: 'ignore' })
    bunInstall()
  } else {
    console.error(`🚨 bun install failed: ${stderr.split('\n')[0]}`)
    process.exit(1)
  }
}
console.info('\n🎉 Done.')

import { execFileSync, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'

const gui = join(import.meta.dirname, '..')
const ghosttyVendor = join(gui, 'vendor/ghostty')
const patch = join(ghosttyVendor, 'ios-external-backend.patch')
const vncLock = join(import.meta.dirname, 'royalvnc.resolved')
const royalVNCSource = {
  url: 'https://github.com/royalapplications/royalvnc.git',
  revision: '92d4427c73817d8f849bb289ff190aa4b40c44ea',
}

function checkout(directory: string, repository: string, revision: string) {
  mkdirSync(directory, { recursive: true })
  if (existsSync(join(directory, '.git', 'HEAD'))) {
    const head = spawnSync('git', ['rev-parse', 'HEAD'], { cwd: directory, encoding: 'utf8' })
    if (head.status === 0 && head.stdout.trim() === revision) return
  }
  execFileSync('git', ['init', '-q'], { cwd: directory, stdio: 'inherit' })
  execFileSync('git', ['fetch', '--depth', '1', repository, revision], { cwd: directory, stdio: 'inherit' })
  execFileSync('git', ['checkout', '--detach', 'FETCH_HEAD'], { cwd: directory, stdio: 'inherit' })
}

export function prepareNativeDependencies(cache: string) {
  const versions = readFileSync(join(ghosttyVendor, 'versions.env'), 'utf8')
  const ghosttyRevision = /^GHOSTTYKIT_REV=([a-f0-9]{40})$/m.exec(versions)?.[1]
  const ghosttyRepository = /^GHOSTTYKIT_REPO=(https:\/\/[^\s]+)$/m.exec(versions)?.[1]
  if (!ghosttyRevision || !ghosttyRepository) throw new Error('Missing pinned GhosttyKit source')
  const identity = createHash('sha256').update(versions).update(readFileSync(patch))
    .update(royalVNCSource.revision).update(readFileSync(vncLock)).digest('hex').slice(0, 16)
  const output = join(cache, identity)
  const ghostty = join(output, 'ghostty')
  const ghosttyLibrary = join(ghostty, 'macos/GhosttyKit.xcframework/macos-arm64/libghostty-internal-fat.a')
  if (!existsSync(ghosttyLibrary)) {
    checkout(ghostty, ghosttyRepository, ghosttyRevision)
    const reverse = ['apply', '--reverse', '--check', patch]
    const alreadyPatched = spawnSync('git', reverse, { cwd: ghostty, stdio: 'ignore' }).status === 0
    if (!alreadyPatched) execFileSync('git', ['apply', patch], { cwd: ghostty, stdio: 'inherit' })
    const zig = execFileSync('bash', [join(gui, 'scripts/ghosttykit-zig.sh'), 'resolve'], { encoding: 'utf8' }).trim()
    const commandLineSDK = '/Library/Developer/CommandLineTools/SDKs/MacOSX26.sdk'
    const SDKROOT = process.env.SDKROOT || (existsSync(commandLineSDK) ? commandLineSDK :
      execFileSync('xcrun', ['--sdk', 'macosx', '--show-sdk-path'], { encoding: 'utf8' }).trim())
    // zig rebases generator paths against dependency directories in the global cache.
    const cwd = realpathSync(ghostty)
    const zigCache = resolve(cwd, process.env.ZIG_GLOBAL_CACHE_DIR ||
      join(process.env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'zig'))
    mkdirSync(zigCache, { recursive: true })
    const ZIG_GLOBAL_CACHE_DIR = realpathSync(zigCache)
    execFileSync(zig, ['build', '-j1', '-Demit-xcframework=true', '-Dxcframework-target=native',
      '-Demit-macos-app=false', '-Doptimize=ReleaseFast'], { cwd, env: { ...process.env, SDKROOT, ZIG_GLOBAL_CACHE_DIR }, stdio: 'inherit' })
  }

  const vnc = join(output, 'royalvnc')
  const build = join(output, 'royalvnc-build')
  const vncLibrary = join(build, 'out/Products/Release/libRoyalVNCKit.dylib')
  // swift modules only load under the compiler and sdk that built them, so a toolchain change rebuilds.
  const toolchain = execFileSync('swift', ['--version'], { encoding: 'utf8' }) +
    execFileSync('xcrun', ['--sdk', 'macosx', '--show-sdk-build-version'], { encoding: 'utf8' })
  const stamp = join(build, 'toolchain')
  if (!existsSync(vncLibrary) || !existsSync(stamp) || readFileSync(stamp, 'utf8') !== toolchain) {
    rmSync(build, { recursive: true, force: true })
    checkout(vnc, royalVNCSource.url, royalVNCSource.revision)
    copyFileSync(vncLock, join(vnc, 'Package.resolved'))
    execFileSync('swift', ['build', '--package-path', vnc, '--scratch-path', build,
      '--disable-automatic-resolution', '--configuration', 'release', '--jobs', '1',
      '--product', 'RoyalVNCKit'], { stdio: 'inherit' })
    writeFileSync(stamp, toolchain)
  }
  if (!existsSync(ghosttyLibrary) || !existsSync(vncLibrary))
    throw new Error('The AppKit terminal or screen-sharing library is missing')
  return output
}

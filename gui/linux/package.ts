import { execFileSync } from 'node:child_process'
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import sharp from '../tools/node_modules/sharp'

const { values } = parseArgs({ options: { build: { type: 'string' }, out: { type: 'string' }, 'vte-source': { type: 'string' } } })
if (process.platform !== 'linux' || !values.build || !values.out || !values['vte-source']) {
  throw new Error('usage on Linux: bun package.ts --build <directory> --vte-source <vte-source.tar.xz> --out <file.flatpak>')
}
const appId = 'dev.teammachine.TeamMachine'
const build = resolve(values.build)
const out = resolve(values.out)
const stage = mkdtempSync(join(dirname(out), '.team-machine-flatpak-'))
const app = join(stage, 'app')
const repo = join(stage, 'repo')
const files = join(app, 'files')

function flatpak(...args: string[]) {
  execFileSync('flatpak', args, { stdio: 'inherit' })
}

function install(source: string, target: string, mode = 0o644) {
  const dest = join(files, target)
  mkdirSync(dirname(dest), { recursive: true })
  copyFileSync(source, dest)
  chmodSync(dest, mode)
}

try {
  flatpak('build-init', app, appId, 'org.gnome.Sdk', 'org.gnome.Platform', '50')
  const program = 'lib/team-machine'
  install(join(build, 'one-linux-host'), join(program, 'one-linux-host'), 0o755)
  for (const file of ['app.js', 'peach-linux.node', 'libvte-2.91-gtk4.so.0']) {
    install(join(build, file), join(program, file))
  }
  install(resolve(values['vte-source']), 'share/doc/vte/vte-0.84.0.tar.xz')
  install(join(import.meta.dirname, 'team-machine'), 'bin/team-machine', 0o755)
  install(join(import.meta.dirname, appId + '.desktop'), join('share/applications', appId + '.desktop'))
  const iconDir = join(files, 'share/icons/hicolor/512x512/apps')
  mkdirSync(iconDir, { recursive: true })
  await sharp(join(import.meta.dirname, '../assets/icon.png'))
    .resize(512, 512)
    .png()
    .toFile(join(iconDir, appId + '.png'))
  flatpak('build-finish', '--command=team-machine', '--socket=wayland', '--device=dri', '--share=network', app)
  flatpak('build-export', repo, app)
  flatpak('build-bundle', repo, out, appId)
} finally {
  rmSync(stage, { recursive: true, force: true })
}

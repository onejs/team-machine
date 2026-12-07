// Render filesystem paths the way humans read them: the home dir as `~`.
// The web client can't assume the daemon's $HOME (Team Machine is distributed and a
// path may belong to a remote machine), so this collapses the universal macOS /
// Linux home layouts — `/Users/<user>/…` and `/home/<user>/…`, plus root's
// `/var/root` — to `~`. Paths already tildified (mock/demo data) pass through.
export function displayPath(path?: string | null): string {
  if (!path) return ''
  if (path.startsWith('~')) return path
  const home = path.match(/^\/(?:Users|home)\/[^/]+(\/.*)?$/)
  if (home) return `~${home[1] ?? ''}`
  if (path === '/var/root' || path === '/root') return '~'
  return path
}

const mainTracking = 'refs/remotes/origin/main'

export function originFetch(
  refspec: string,
  probe: (...args: string[]) => string,
  scope: { tracking?: string; visible?: string[]; prune?: boolean } = {},
): string[] {
  const args: string[] = []
  let tip = ''
  for (const ref of new Set([scope.tracking ?? mainTracking, mainTracking])) {
    const oid = probe('--no-lazy-fetch', 'rev-parse', '--verify', '--quiet', `${ref}^{commit}`)
    if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(oid)) continue
    tip = oid
    args.push('-c', 'fetch.hideRefs=refs/', '-c', 'fetch.hideRefs=HEAD', '-c', `fetch.hideRefs=!${ref}`)
    for (const visible of scope.visible ?? []) args.push('-c', `fetch.hideRefs=!${visible}`)
    break
  }
  args.push(
    'fetch', '--quiet', '--no-tags', '--no-write-fetch-head', '--no-recurse-submodules',
    '--no-auto-maintenance', '--no-write-commit-graph',
  )
  if (tip) args.push(`--negotiation-tip=${tip}`)
  if (scope.prune) args.push('--prune', '--no-prune-tags', '--refmap=')
  args.push('origin', refspec)
  return args
}

import { groupedQueries } from 'limesync:app'
import { getQuery as getRegisteredQuery } from './core'

export function resolveDaemonQueryAst(name: string, args: readonly unknown[]): unknown {
  const [namespace, queryName, extra] = name.split('.')
  const query = (
    groupedQueries as unknown as Record<
      string,
      Record<string, (args?: unknown) => unknown>
    >
  )[namespace]?.[queryName]
  if (!namespace || !queryName || extra || !query) {
    throw new Error(`unknown Team Machine query: ${name}`)
  }
  if (args.length > 1) {
    throw new Error(`Team Machine query ${name} received ${args.length} arguments`)
  }
  // resolve through the registry createZeroClient already built so the
  // native host receives the same AST as every other limesync query path.
  const request =
    args.length === 0
      ? getRegisteredQuery(query as never)
      : getRegisteredQuery(query as never, args[0] as never)
  return (
    request as unknown as {
      query: { fn: (input: { args: unknown }) => { ast: unknown } }
    }
  ).query.fn({ args: args[0] }).ast
}

/**
 * The embedded Rust daemon runs with `query_resolution: None` and expects
 * AST-based query puts, whereas native Zero's JS client emits named query puts
 * (`{ op: 'put', hash, name, args }`) for servers that resolve queries by name.
 * Rewrite direct-daemon `/pull` patches to ASTs while leaving cloud traffic untouched.
 */
export function rewriteDirectDaemonPullBody(
  rawBody: string,
  resolveAst: (name: string, args: readonly unknown[]) => unknown = resolveDaemonQueryAst,
): string {
  const parsed = JSON.parse(rawBody) as {
    queries?: {
      patch?: Array<{
        op?: unknown
        hash?: unknown
        name?: unknown
        args?: unknown
        ast?: unknown
      }>
    }
  }
  const patch = parsed?.queries?.patch
  if (!Array.isArray(patch)) return rawBody
  let changed = false
  const nextPatch = patch.map((entry) => {
    if (
      entry &&
      entry.op === 'put' &&
      typeof entry.name === 'string' &&
      entry.ast === undefined
    ) {
      changed = true
      const args = Array.isArray(entry.args) ? entry.args : []
      return {
        op: 'put',
        hash: entry.hash,
        ast: resolveAst(entry.name, args),
      }
    }
    return entry
  })
  if (!changed) return rawBody
  return JSON.stringify({
    ...parsed,
    queries: {
      ...parsed.queries,
      patch: nextPatch,
    },
  })
}

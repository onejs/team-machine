import type { initZqlBuilder } from './queryBuilderInit'

type ZqlBuilder = ReturnType<typeof initZqlBuilder>

declare function require(id: string): typeof import('./queryBuilderInit')

let activeBuilder: ZqlBuilder | undefined

export function registerZqlBuilder(builder: ZqlBuilder): void {
  activeBuilder = builder
}

function resolveBuilder(): ZqlBuilder {
  if (activeBuilder) return activeBuilder
  // Bun/Node unit tests and headless scripts may invoke query builders directly without ProvideZero.
  if (typeof require === 'function') {
    activeBuilder = require('./queryBuilderInit').initZqlBuilder()
    return activeBuilder
  }
  throw new Error('Zero query builder is not initialized')
}

// Lazy proxy so importing query definitions never evaluates limesync/zero or
// zeroSchema.ts at app startup until a query is actually executed.
export const zql: ZqlBuilder = new Proxy({} as ZqlBuilder, {
  get(_target, prop, receiver) {
    return Reflect.get(resolveBuilder(), prop, receiver)
  },
})

// keyed by function reference so release minification cannot break singular fallback detection.
const singularQueries = new WeakSet<(...args: never[]) => unknown>()

export function markSingularQuery<T extends (...args: never[]) => unknown>(fn: T): T {
  singularQueries.add(fn)
  return fn
}

export function isSingularQuery(fn: unknown): boolean {
  return typeof fn === 'function' && singularQueries.has(fn as (...args: never[]) => unknown)
}

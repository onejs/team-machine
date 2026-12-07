// React Compiler health check.
//
// Runs the React Compiler the way One's production build runs it for the requested
// target (Babel's babel-plugin-react-compiler for iOS, oxc-transform-react elsewhere)
// over the app's own source, and reports which functions it could not memoize. A
// component that fails re-renders unmemoized on every parent render, which on mobile is
// the difference between a cheap state change and a full subtree rebuild.
//
// Informational by default. Pass --max-failures <n> to gate it once the number is stable.
//
//   bun run check:react-compiler
//   bun run check:react-compiler -- --target android --verbose
//   bun run check:react-compiler -- --max-failures 20

import { readFileSync, readdirSync, statSync } from 'node:fs'
import path from 'node:path'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'

const framework = path.resolve(process.env.ONE_V3_ROOT ?? path.join(homedir(), 'contrast'))
const require = createRequire(path.join(framework, 'packages/one-bundler/package.json'))

const GUI_ROOT = path.resolve(import.meta.dirname, '..')
// mirrors packages/one-bundler/src/reactCompiler.ts
const reactCompilerOptions = {
  target: '19',
  environment: { enableCustomTypeDefinitionForReanimated: true },
}

const SOURCE_DIRS = ['app', 'features', 'interface', 'flows']
const SKIP_DIR = new Set(['node_modules', '__tests__', '__snapshots__', '.expo', 'dist', 'build'])

const args = process.argv.slice(2)
const flag = (name: string) => {
  const index = args.indexOf(name)
  return index === -1 ? null : args[index + 1]
}
const verbose = args.includes('--verbose')
const target = flag('--target') ?? 'ios'
if (!['ios', 'android', 'web', 'macos'].includes(target)) throw new Error(`unknown --target ${target}`)
const maxFailures = flag('--max-failures') == null ? null : Number(flag('--max-failures'))
const babel = target === 'ios'
// platform files one resolves for this target; every other platform suffix is unreachable
const ownSuffixes = new Set([target, target === 'web' ? 'web' : 'native'])
const platformSuffix = /\.(ios|android|web|macos|linux|windows|native)\.tsx?$/

function* walk(dir: string): Generator<string> {
  for (const entry of readdirSync(dir)) {
    if (SKIP_DIR.has(entry)) continue
    const full = path.join(dir, entry)
    if (statSync(full).isDirectory()) yield* walk(full)
    // one's default include: .ts/.tsx outside node_modules and api routes
    else if (/\.tsx?$/.test(entry) && ownSuffixes.has(platformSuffix.exec(entry)?.[1] ?? target) && !entry.includes('+api.') && !/\.(test|spec)\./.test(entry)) yield full
  }
}

const files = SOURCE_DIRS.flatMap((dir) => [...walk(path.join(GUI_ROOT, dir))]).sort()

// the compiler reports CompileSkip for an opted-out function only when it would otherwise
// compile cleanly; with a validation error it reports CompileError and the directive is lost.
function optedOutFunctionLines(ast) {
  const lines = new Set()
  const seen = new Set()
  const visit = (node) => {
    if (!node || typeof node !== 'object' || seen.has(node)) return
    seen.add(node)
    if (Array.isArray(node)) {
      for (const child of node) visit(child)
      return
    }
    if (node.body?.directives?.some((d) => d.value?.value === 'use no memo') && node.loc) {
      lines.add(node.loc.start.line)
    }
    for (const key of Object.keys(node)) {
      if (key === 'loc' || key === 'leadingComments' || key === 'trailingComments') continue
      visit(node[key])
    }
  }
  visit(ast)
  return lines
}

let memoized = 0
let optedOut = 0
let diagnosticCount = 0
const failures = [] // { file, line, name, reason }
const parseFailures = []

if (babel) {
  const { parseSync, transformFromAstSync } = require('@babel/core')
  const plugin = require.resolve('babel-plugin-react-compiler')
  for (const file of files) {
    const src = readFileSync(file, 'utf8')
    if (src.startsWith('// disable-compiler')) continue
    const rel = path.relative(GUI_ROOT, file)
    const babelOptions = {
      filename: file,
      babelrc: false,
      configFile: false,
      parserOpts: { plugins: file.endsWith('.tsx') ? ['typescript', 'jsx'] : ['typescript'] },
    }
    const ast = parseSync(src, babelOptions)
    const optOutLines = optedOutFunctionLines(ast)
    optedOut += optOutLines.size
    const failed = new Map()
    const logEvent = (_filename, event) => {
      const line = event.fnLoc?.start?.line
      if (event.kind === 'CompileSuccess') memoized++
      if (event.kind === 'CompileError' || event.kind === 'PipelineError') {
        diagnosticCount++
        if (optOutLines.has(line)) return
        const key = `${line}:${event.fnLoc?.start?.column}`
        if (!failed.has(key)) {
          const reason = event.detail?.reason ?? event.detail?.options?.reason ?? String(event.data ?? 'pipeline error')
          failed.set(key, { file: rel, line, name: event.fnName ?? null, reason: reason.split('\n')[0] })
        }
      }
    }
    transformFromAstSync(ast, src, {
      ...babelOptions,
      code: false,
      plugins: [[plugin, { ...reactCompilerOptions, logger: { logEvent } }]],
    })
    failures.push(...failed.values())
  }
} else {
  const { transform } = require('oxc-transform-react')
  for (const file of files) {
    const src = readFileSync(file, 'utf8')
    if (src.startsWith('// disable-compiler')) continue
    const rel = path.relative(GUI_ROOT, file)
    const result = await transform(file, src, { jsx: 'preserve', reactCompiler: reactCompilerOptions })
    if (result.fatal) {
      parseFailures.push({ file: rel, message: String(result.errors?.[0]?.message ?? 'fatal') })
      continue
    }
    // each compiled function allocates its cache with one `_c(n)` call; oxc diagnostics
    // carry no function location, so each one is listed on its own.
    memoized += result.code.match(/\b_c\(\d+\)/g)?.length ?? 0
    optedOut += src.match(/^\s*['"]use no memo['"]/gm)?.length ?? 0
    for (const error of result.errors ?? []) {
      diagnosticCount++
      const offset = error.labels?.[0]?.start
      const line = offset == null ? null : src.slice(0, offset).split('\n').length
      failures.push({ file: rel, line, name: null, reason: String(error.message).split('\n')[0] })
    }
  }
}

const failureLabel = babel ? 'functions failed' : 'diagnostics'
console.log(`React Compiler health for ${target} (${babel ? 'babel-plugin-react-compiler' : 'oxc-transform-react'})`)
console.log(`  files scanned:        ${files.length}`)
console.log(`  functions memoized:   ${memoized}`)
console.log(`  ${`${failureLabel}:`.padEnd(22)}${failures.length}`)
if (babel) console.log(`  diagnostics:          ${diagnosticCount}`)
console.log(`  opt-outs:             ${optedOut}`)
if (parseFailures.length) console.log(`  parse failures:       ${parseFailures.length}`)
if (babel) {
  const total = memoized + failures.length
  console.log(`  memoized rate:        ${total ? ((memoized / total) * 100).toFixed(1) : '100.0'}%`)
}

const byFile = [...failures.reduce((m, f) => m.set(f.file, (m.get(f.file) ?? 0) + 1), new Map())].sort(
  (a, b) => b[1] - a[1],
)
if (byFile.length) {
  console.log(`\nworst files:`)
  for (const [file, count] of byFile.slice(0, verbose ? byFile.length : 15)) {
    console.log(`  ${String(count).padStart(3)}  ${file}`)
  }
}

if (verbose && failures.length) {
  console.log(`\nall ${failureLabel}:`)
  for (const f of failures) console.log(`  ${f.file}:${f.line ?? '?'}${f.name ? ` ${f.name}` : ''}  ${f.reason}`)
} else if (failures.length) {
  const reasons = [...failures.reduce((m, f) => m.set(f.reason, (m.get(f.reason) ?? 0) + 1), new Map())]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 10)
  console.log(`\ntop reasons:`)
  for (const [reason, count] of reasons) console.log(`  ${String(count).padStart(3)}  ${reason}`)
}

if (parseFailures.length && verbose) {
  console.log(`\nparse failures:`)
  for (const f of parseFailures) console.log(`  ${f.file}  ${f.message}`)
}

if (maxFailures != null && failures.length > maxFailures) {
  console.log(`\nFAIL: ${failures.length} ${failureLabel} exceeds --max-failures ${maxFailures}`)
  process.exit(1)
}

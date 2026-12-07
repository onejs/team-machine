#!/usr/bin/env bun
// writes docs-site/reference/cli/*.md by walking `tm help` recursively.
// usage: bun scripts/docs/gen-cli-reference.ts [--tm <binary>] [--out <dir>]
import { mkdir, readdir, rm, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'

const args = process.argv.slice(2)
const flag = (name: string, fallback: string) => {
  const at = args.indexOf(name)
  return at >= 0 ? args[at + 1]! : fallback
}
const tm = flag('--tm', 'tm')
const outDir = resolve(flag('--out', join(import.meta.dir, '../../docs-site/reference/cli')))

// plumbing verbs that user docs leave out
const internalVerbs = new Set([
  'landing-check',
  'tmp',
  'finish-notice',
  'service-token',
  'source',
  'compact-at',
  'policy',
  'help',
])

type Node = { path: string[]; summary: string; help: string; children: Node[] }

async function help(path: string[]): Promise<string> {
  const proc = Bun.spawn([tm, ...path, '--help'], { stdout: 'pipe', stderr: 'pipe' })
  const [out, code] = await Promise.all([new Response(proc.stdout).text(), proc.exited])
  if (code !== 0) throw new Error(`tm ${path.join(' ')} --help exited ${code}`)
  const bin = tm.split('/').at(-1) || 'tm'
  const binPattern = bin === 'tm' ? null : new RegExp(`(?<=Usage: |       )${bin.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?=\\s)`, 'g')
  return out
    .split('\n')
    .map((line) => {
      const trimmed = line.trimEnd()
      return binPattern ? trimmed.replace(binPattern, 'tm') : trimmed
    })
    .join('\n')
    .trim()
}

function subcommands(text: string): { name: string; summary: string }[] {
  const lines = text.split('\n')
  const start = lines.findIndex((line) => line === 'Commands:')
  if (start < 0) return []
  const found: { name: string; summary: string }[] = []
  for (const line of lines.slice(start + 1)) {
    if (/^\S/.test(line)) break
    const match = line.match(/^  ([a-z][\w-]*)\s{2,}(.*)$/)
    if (match) found.push({ name: match[1]!, summary: match[2]! })
  }
  return found
}

async function walk(path: string[], summary: string): Promise<Node> {
  const text = await help(path)
  const children = await Promise.all(
    subcommands(text)
      .filter((child) => child.name !== 'help' && !(path.length === 0 && internalVerbs.has(child.name)))
      .map((child) => walk([...path, child.name], child.summary))
  )
  return { path, summary, help: text, children }
}

function flatten(node: Node): Node[] {
  return [node, ...node.children.flatMap(flatten)]
}

const quote = (text: string) => JSON.stringify(text)

function page(root: Node, order: number): string {
  const name = `tm ${root.path.join(' ')}`
  const sections = flatten(root)
    .map((node, index) => {
      const heading = index === 0 ? '' : `## tm ${node.path.join(' ')}\n\n`
      return `${heading}\`\`\`text\n${node.help}\n\`\`\``
    })
    .join('\n\n')
  return [
    '---',
    `title: ${quote(name)}`,
    `description: ${quote(root.summary)}`,
    `order: ${order}`,
    '---',
    '',
    sections,
    '',
  ].join('\n')
}

const top = subcommands(await help([]))
  .filter((command) => !internalVerbs.has(command.name))
  .sort((a, b) => a.name.localeCompare(b.name))
const roots = await Promise.all(top.map((command) => walk([command.name], command.summary)))

await mkdir(outDir, { recursive: true })
for (const file of await readdir(outDir)) {
  if (file.endsWith('.md')) await rm(join(outDir, file))
}

const index = [
  '---',
  'title: "CLI reference"',
  'description: "Every tm session command with its flags, generated from the binary."',
  'order: 1',
  '---',
  '',
  'This reference is generated from `tm help`. Run `tm <command> --help` for the same text on your machine.',
  '',
  ...roots.map((root) => `- [\`tm ${root.path[0]}\`](/reference/cli/${root.path[0]}): ${root.summary}`),
  '',
].join('\n')
await writeFile(join(outDir, 'index.md'), index)
for (const [at, root] of roots.entries()) {
  await writeFile(join(outDir, `${root.path[0]}.md`), page(root, at + 2))
}
console.log(`wrote ${roots.length + 1} pages to ${outDir}`)

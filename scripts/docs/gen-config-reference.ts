#!/usr/bin/env bun
// writes docs-site/reference/config.md from config/config.schema.json.
// usage: bun scripts/docs/gen-config-reference.ts [--schema <path>] [--out <path>]
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { dirname, resolve } from 'node:path'

type Schema = {
  $ref?: string
  $defs?: Record<string, Schema>
  title?: string
  description?: string
  type?: string | string[]
  format?: string
  enum?: (string | number | boolean | null)[]
  const?: unknown
  default?: unknown
  properties?: Record<string, Schema>
  additionalProperties?: boolean | Schema
  items?: Schema
  oneOf?: Schema[]
  anyOf?: Schema[]
  allOf?: Schema[]
}

const args = process.argv.slice(2)
const flag = (name: string, fallback: string) => {
  const at = args.indexOf(name)
  return at >= 0 ? args[at + 1]! : fallback
}
const schemaPath = resolve(flag('--schema', resolve(import.meta.dir, '../../config/config.schema.json')))
const outPath = resolve(flag('--out', resolve(import.meta.dir, '../../docs-site/reference/config.md')))

const root: Schema = JSON.parse(await readFile(schemaPath, 'utf8'))
const defs = root.$defs ?? {}

function refName(schema: Schema): string | null {
  return schema.$ref?.startsWith('#/$defs/') ? schema.$ref.slice('#/$defs/'.length) : null
}

function deref(schema: Schema): Schema {
  const name = refName(schema)
  if (name && defs[name]) return defs[name]!
  if (schema.anyOf) {
    const nonNull = schema.anyOf.filter((entry) => entry.type !== 'null')
    if (nonNull.length === 1) return deref(nonNull[0]!)
  }
  return schema
}

function formatType(schema: Schema, depth = 0): string {
  if (depth > 3) return 'object'
  const ref = refName(schema)
  if (ref) {
    const target = defs[ref]
    if (!target) return ref
    if (target.enum) return target.enum.map((v) => `\`${v}\``).join(' \\| ')
    if (target.oneOf || target.anyOf) return formatType(target, depth + 1)
    if (target.type === 'object' || target.properties) return 'object'
    return formatType(target, depth + 1)
  }
  if (schema.enum) return schema.enum.map((v) => `\`${v}\``).join(' \\| ')
  if (schema.anyOf) {
    const parts = schema.anyOf.filter((entry) => entry.type !== 'null').map((entry) => formatType(entry, depth + 1))
    const unique = [...new Set(parts)]
    return unique.join(' \\| ') || 'any'
  }
  if (schema.oneOf) {
    const parts = schema.oneOf.map((entry) => {
      if (entry.const !== undefined) return `\`${entry.const}\``
      if (entry.type === 'string' && entry.enum) return entry.enum.map((v) => `\`${v}\``).join(' \\| ')
      if (entry.properties) {
        const keys = Object.keys(entry.properties)
        if (keys.length === 1) return `{ ${keys[0]} }`
      }
      return formatType(entry, depth + 1)
    })
    const unique = [...new Set(parts)]
    return unique.length <= 4 ? unique.join(' \\| ') : 'variant'
  }
  if (schema.type === 'array') {
    const item = schema.items ? formatType(schema.items, depth + 1) : 'any'
    return `${item}[]`
  }
  if (schema.type === 'object') {
    if (schema.additionalProperties && typeof schema.additionalProperties === 'object') {
      const val = formatType(schema.additionalProperties, depth + 1)
      return `map<string, ${val}>`
    }
    return 'object'
  }
  if (Array.isArray(schema.type)) {
    return schema.type.filter((t) => t !== 'null').join(' \\| ') || 'any'
  }
  if (schema.type) return schema.type
  return 'object'
}

function cleanDescription(text?: string): string {
  if (!text) return ''
  const first = text.trim().split(/\n\s*\n/)[0]!.replace(/\s+/g, ' ').trim()
  return first.replace(/\|/g, '\\|')
}

function formatDefault(value: unknown): string {
  if (value === undefined || value === null) return ''
  if (typeof value === 'string') return value === '' ? '' : `\`${value}\``
  if (typeof value === 'number' || typeof value === 'boolean') return `\`${value}\``
  if (Array.isArray(value) && value.length === 0) return '`[]`'
  if (typeof value === 'object' && Object.keys(value as Record<string, unknown>).length === 0) return '`{}`'
  return ''
}

function describeField(schema: Schema, resolved: Schema): string {
  const desc = cleanDescription(schema.description ?? resolved.description)
  const def = formatDefault(schema.default ?? resolved.default)
  if (desc && def) return `${desc} (default: ${def})`
  if (desc) return desc
  if (def) return `Default: ${def}`
  if (resolved.properties) {
    const keys = Object.keys(resolved.properties)
    if (keys.length > 0 && keys.length <= 6) {
      return `Fields: ${keys.map((k) => `\`${k}\``).join(', ')}`
    }
    if (keys.length > 6) {
      return `Fields: ${keys.slice(0, 5).map((k) => `\`${k}\``).join(', ')}, and ${keys.length - 5} more`
    }
  }
  return ''
}

function renderObjectTable(properties: Record<string, Schema>): string {
  const keys = Object.keys(properties).sort((a, b) => a.localeCompare(b))
  const rows = keys.map((key) => {
    const raw = properties[key]!
    const resolved = deref(raw)
    const type = formatType(raw)
    const notes = describeField(raw, resolved)
    return `| \`${key}\` | ${type} | ${notes} |`
  })
  return ['| Key | Type | Notes |', '| --- | --- | --- |', ...rows].join('\n')
}

const sectionSummaries: Record<string, string> = {
  artifacts: 'Artifact capture and background sync settings.',
  daemon: 'Daemon service and launchd supervision settings.',
  healing: 'Automatic refusal, quota and recovery behavior.',
  inbox: 'Inbox retention, notification rules and alert triage settings.',
  resume: 'Model and environment used by `tm session resume` query matching.',
  session: 'Idle reaping, nudges, priority and close grace for sessions.',
  sidecars: 'Named event-driven sidecars (such as automatic session titles).',
  sites: 'Automatic dev-server port discovery and sharing.',
  speech: 'Voice dictation transcription engine and language settings.',
  tasks: 'Task mirroring and closed-task retention.',
  terminal: 'Ended-session terminal log retention and disk budget.',
  tunnel: 'Remote phone and web access tunnel settings.',
  worktree: 'Managed worktree idle windows, setup hooks and retirement cleanup.',
}

const configProps = root.properties ?? {}
const configSections = Object.keys(configProps)
  .sort((a, b) => a.localeCompare(b))
  .map((section) => {
    const raw = configProps[section]!
    const resolved = deref(raw)
    const intro = sectionSummaries[section] ?? cleanDescription(raw.description ?? resolved.description)
    const heading = `### \`${section}\``
    if (resolved.properties && Object.keys(resolved.properties).length > 0) {
      return [heading, ...(intro ? ['', intro] : []), '', renderObjectTable(resolved.properties)].join('\n')
    }
    const type = formatType(raw)
    return [heading, '', ...(intro ? [intro, ''] : []), `Type: ${type}.`].join('\n')
  })

const fileDefs: { name: string; file: string; summary: string; expand?: boolean }[] = [
  { name: 'EngineFile', file: 'fleet.ts settings', summary: 'Placement, windows, disk floors, execution targets, machine overrides and the engine\'s timings, under `settings` in `fleet.ts` (or a `machines.<id>.settings` entry). A timing left unset turns its behavior off; the engine ships no values of its own.', expand: true },
  { name: 'MachineAlertPolicy', file: 'machine-alerts.yaml', summary: 'Routing rules for host health, disk and process hygiene alerts.' },
]

const fileSections = fileDefs
  .filter(({ name }) => defs[name]?.properties)
  .map(({ name, file, summary, expand }) => {
    const target = defs[name]!
    const blocks = expand
      ? Object.keys(target.properties!)
          .sort((a, b) => a.localeCompare(b))
          .flatMap((key) => {
            const raw = target.properties![key]!
            const fields = deref(raw).properties
            if (!fields || Object.keys(fields).length === 0) return []
            const intro = cleanDescription(raw.description ?? deref(raw).description)
            return [[`#### \`${key}\``, ...(intro ? ['', intro] : []), '', renderObjectTable(fields)].join('\n')]
          })
      : []
    return [`### \`${file}\``, '', summary, '', renderObjectTable(target.properties!), ...blocks.flatMap((block) => ['', block])].join('\n')
  })

const doc = `---
title: Configuration reference
description: Every setting and its supported values, generated from the JSON Schema.
order: 20
---

<!-- Generated by bun scripts/docs/gen-config-reference.ts from config/config.schema.json. -->

Team Machine reads [your tree](/concepts/the-tree) at \`~/.team-machine/config/\`, this machine's values in \`~/.team-machine/settings.json\`, and a repository's \`.team-machine/\`. The \`define*\` types in the \`team-machine\` package describe each tree file; this page lists the settings those files carry.

\`\`\`sh
tm context get <path>         # read an effective setting
tm context set <path> <value> # update a local setting
tm context edit               # open settings.json in $EDITOR
tm context explain <path>     # show which file supplied an effective value
tm context check              # validate local and synced configuration
tm context schema             # print the full JSON Schema
\`\`\`

The complete [JSON Schema](/reference/config.schema.json) is checked in at \`config/config.schema.json\`.

## This machine's settings (\`settings.json\`, \`.team-machine/config.yaml\`)

${configSections.join('\n\n')}

## Fleet settings

${fileSections.join('\n\n')}
`

await mkdir(dirname(outPath), { recursive: true })
await writeFile(outPath, doc)
console.log(`wrote ${outPath}`)

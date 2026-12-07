#!/usr/bin/env bun
// add one or more phosphor icons to the project as plain svg components
// (every platform). adapted from ~/chat's generator, standalone (no @take-out/cli).
//
//   bun scripts/icon/add-phosphor.ts Desktop Plus GearSix --weight=regular
//   bun scripts/icon/add-phosphor.ts Desktop --weight=duotone
//
// writes interface/icons/phosphor/<Name>Icon.tsx on solidIcon from
// interface/icons/icon.tsx, which takes size and a theme color name.

import { mkdir, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const PHOSPHOR_BASE = 'https://raw.githubusercontent.com/phosphor-icons/core/main/assets'

type Weight = 'regular' | 'bold' | 'duotone' | 'fill' | 'light' | 'thin'

async function fetchPhosphorIcon(name: string, weight: Weight): Promise<string> {
  const kebabName = name
    .replace(/([A-Z])/g, '-$1')
    .toLowerCase()
    .replace(/^-/, '')
  const filename = weight === 'regular' ? `${kebabName}.svg` : `${kebabName}-${weight}.svg`
  const url = `${PHOSPHOR_BASE}/${weight}/${filename}`
  const response = await fetch(url)
  if (!response.ok) {
    throw new Error(`failed to fetch icon: ${url} (${response.status})`)
  }
  return response.text()
}

// phosphor's own svg root paints with currentColor, as solidIcon's does, so each
// shape carries over as written once its attributes are spelled for jsx
function extractShapes(svg: string): string[] {
  return [...svg.matchAll(/<(path|rect|circle|line|polyline|polygon|ellipse)\b([^>]*?)\s*\/?>/g)].map(
    ([, tag, attributes]) =>
      `<${tag}${attributes!
        .replace(/\s*fill="currentColor"/g, '')
        .replace(/-([a-z])/g, (_, letter: string) => letter.toUpperCase())} />`,
  )
}

function generateIconComponent(name: string, svg: string): string {
  const pascalName = name.charAt(0).toUpperCase() + name.slice(1)
  const shapes = extractShapes(svg)
  if (shapes.length === 0) {
    throw new Error(`no shapes found in SVG for ${name}`)
  }
  const body =
    shapes.length === 1
      ? `  ${shapes[0]},`
      : `  <>\n${shapes.map((shape) => `    ${shape}`).join('\n')}\n  </>,`
  return `import { solidIcon } from '../icon'

export const ${pascalName}Icon = solidIcon(
${body}
)
`
}

const args = process.argv.slice(2)
const weightArg = args.find((a) => a.startsWith('--weight='))
const weight = (weightArg?.split('=')[1] || 'regular') as Weight
const names = args.filter((a) => !a.startsWith('--'))

if (names.length === 0) {
  console.error('usage: bun scripts/icon/add-phosphor.ts <IconName...> [--weight=regular|bold|duotone|fill|light|thin]')
  process.exit(1)
}

const here = dirname(fileURLToPath(import.meta.url))
const iconsDir = join(here, '..', '..', 'interface', 'icons', 'phosphor')
await mkdir(iconsDir, { recursive: true })

for (const iconName of names) {
  console.info(`fetching ${iconName} (${weight})…`)
  const svg = await fetchPhosphorIcon(iconName, weight)
  const componentCode = generateIconComponent(iconName, svg)
  const pascalName = iconName.charAt(0).toUpperCase() + iconName.slice(1)
  const filepath = join(iconsDir, `${pascalName}Icon.tsx`)
  await writeFile(filepath, componentCode, 'utf-8')
  console.info(`  ✓ ${pascalName}Icon`)
}

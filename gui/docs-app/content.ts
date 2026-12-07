import { existsSync } from 'node:fs'
import { readdir, readFile } from 'node:fs/promises'
import { dirname, join, relative, sep } from 'node:path'

export type NavLink = { href: string; title: string }
export type NavSection = { title: string; items: NavLink[] }
export type Heading = { depth: 2 | 3; text: string; id: string }
export type DocsShell = { nav: NavSection[]; links: (NavLink & { mobile?: boolean })[] }
export type DocPage = DocsShell & {
  href: string
  title: string
  description: string
  body: string
  headings: Heading[]
  previous: NavLink | null
  next: NavLink | null
}

type Doc = NavLink & { file: string; order: number; section: string }

// dev runs from gui/ and the static export from gui/docs-app/, both inside the repo
function findContentRoot(dir: string): string {
  const candidate = join(dir, 'docs-site')
  if (existsSync(join(candidate, 'index.md'))) return candidate
  const parent = dirname(dir)
  if (parent === dir) throw new Error('docs-site/ not found above the working directory')
  return findContentRoot(parent)
}
const contentRoot = findContentRoot(process.cwd())

// docs-site/index.md reads as the overview; the home page is only the logo
const overview = '/overview'
const inDir = (dir: string) => (doc: Doc) => doc.section === dir && doc.href !== overview
const sections: { title: string; header?: string; mobile?: boolean; includes: (doc: Doc) => boolean }[] = [
  { title: '', header: 'Overview', mobile: true, includes: (doc) => doc.href === overview },
  { title: 'Getting started', header: 'Getting started', includes: inDir('getting-started') },
  { title: 'Concepts', header: 'Concepts', includes: inDir('concepts') },
  { title: 'Guides', header: 'Guides', mobile: true, includes: inDir('guides') },
  { title: 'Advanced', includes: inDir('advanced') },
  { title: 'Reference', header: 'Reference', includes: inDir('reference') },
  { title: 'CLI commands', header: 'CLI', mobile: true, includes: inDir('reference/cli') },
  { title: 'Help', includes: inDir('') },
]

async function markdownFiles(dir: string): Promise<string[]> {
  const entries = await readdir(dir, { withFileTypes: true })
  const nested = await Promise.all(
    entries.map((entry) => {
      const path = join(dir, entry.name)
      if (entry.isDirectory()) return entry.name === 'public' ? [] : markdownFiles(path)
      return entry.name.endsWith('.md') ? [path] : []
    }),
  )
  return nested.flat()
}

function splitFrontmatter(file: string, source: string) {
  const match = /^---\n([\s\S]*?)\n---\n?/.exec(source)
  if (!match) throw new Error(`${file} has no frontmatter`)
  const data = Bun.YAML.parse(match[1]) as { title?: unknown; description?: unknown; order?: unknown }
  if (typeof data.title !== 'string') throw new Error(`${file} needs a string title`)
  return {
    title: data.title,
    description: typeof data.description === 'string' ? data.description : '',
    order: typeof data.order === 'number' ? data.order : Number.MAX_SAFE_INTEGER,
    body: source.slice(match[0].length),
  }
}

function hrefFor(file: string) {
  const path = relative(contentRoot, file).split(sep).join('/').replace(/\.md$/, '')
  const href = '/' + path.replace(/(^|\/)index$/, '')
  return href === '/' ? overview : href
}

// the heading ids One's Markdown renders
function slugify(text: string) {
  return text
    .trim()
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\p{M}_\s-]/gu, '')
    .replace(/\s/g, '-')
}

function headingsOf(body: string): Heading[] {
  const headings: Heading[] = []
  let fenced = false
  for (const line of body.split('\n')) {
    if (/^\s*(```|~~~)/.test(line)) fenced = !fenced
    const match = !fenced && /^(##|###) +(.+?)\s*#*\s*$/.exec(line)
    if (!match) continue
    const text = match[2].replace(/`([^`]+)`/g, '$1').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    headings.push({ depth: match[1].length as 2 | 3, text, id: slugify(text) })
  }
  return headings
}

let catalog: Promise<DocsShell & { docs: Doc[] }> | undefined

function loadCatalog() {
  catalog ??= (async () => {
    const files = await markdownFiles(contentRoot)
    const docs = await Promise.all(
      files.map(async (file): Promise<Doc> => {
        const { title, order } = splitFrontmatter(file, await readFile(file, 'utf8'))
        const dir = relative(contentRoot, file).split(sep).slice(0, -1).join('/')
        return { file, href: hrefFor(file), title, order, section: dir }
      }),
    )
    const nav = sections.map(({ title, includes }) => ({
      title,
      items: docs
        .filter(includes)
        .sort((a, b) => a.order - b.order || a.title.localeCompare(b.title))
        .map(({ href, title }) => ({ href, title: href === overview ? 'Overview' : title })),
    }))
    const links = sections.flatMap(({ header, mobile }, index) =>
      header ? [{ href: nav[index].items[0].href, title: header, mobile }] : [],
    )
    const listed = new Set(nav.flatMap((section) => section.items.map((item) => item.href)))
    const orphan = docs.find((doc) => !listed.has(doc.href))
    if (orphan) throw new Error(`${orphan.file} is in a folder the docs navigation does not list`)
    return { docs, nav, links }
  })()
  return catalog
}

export async function docHrefs() {
  const { docs } = await loadCatalog()
  return docs.map((doc) => doc.href)
}

export async function docsShell(): Promise<DocsShell> {
  const { nav, links } = await loadCatalog()
  return { nav, links }
}

export async function agentSetupPrompt(): Promise<string> {
  const guide = await readFile(join(contentRoot, 'getting-started/install.md'), 'utf8')
  const prompt = /^```text\n([\s\S]*?)\n```$/m.exec(guide)?.[1]
  if (!prompt) throw new Error('The install guide needs a text block with the agent setup prompt')
  return prompt
}

export async function docPage(href: string): Promise<DocPage | null> {
  const { docs, nav, links } = await loadCatalog()
  const doc = docs.find((entry) => entry.href === href)
  if (!doc) return null
  const { title, description, body } = splitFrontmatter(doc.file, await readFile(doc.file, 'utf8'))
  const order = nav.flatMap((section) => section.items)
  const index = order.findIndex((item) => item.href === href)
  return {
    href,
    title,
    description,
    body,
    headings: headingsOf(body),
    nav,
    links,
    previous: order[index - 1] ?? null,
    next: order[index + 1] ?? null,
  }
}

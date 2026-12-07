import { useLoader, type LoaderProps } from 'one'
import { DocsPage } from '../DocsPage'

export async function generateStaticParams() {
  const { docHrefs } = await import('../content')
  return (await docHrefs()).map((href) => ({ slug: href.slice(1).split('/') }))
}

export async function loader({ params }: LoaderProps) {
  const { docPage } = await import('../content')
  const slug = params.slug
  return docPage('/' + (Array.isArray(slug) ? slug.join('/') : String(slug)))
}

export default function DocsSlug() {
  return <DocsPage page={useLoader(loader)} />
}

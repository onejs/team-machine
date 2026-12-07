import { useLoader } from 'one'
import { HomePage } from '../DocsPage'

export async function loader() {
  const { agentSetupPrompt, docsShell } = await import('../content')
  const [prompt, shell] = await Promise.all([agentSetupPrompt(), docsShell()])
  return { prompt, shell }
}

export default function DocsHome() {
  return <HomePage {...useLoader(loader)} />
}

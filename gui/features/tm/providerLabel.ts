// How a provider/harness id reads in the UI. Title-case by default, so a runner
// configured on the Mac shows up correctly named in the picker, the session
// title, and the tabs with no code change here. The map holds only the ids a
// title-case default gets wrong.
const PROVIDER_LABELS: Record<string, string> = {
  agy: 'Gemini',
  antigravity: 'Antigravity',
  deepseek: 'DeepSeek',
  grok: 'Grok',
  opencode: 'OpenCode',
  'open-code': 'OpenCode',
  openai: 'OpenAI',
  xai: 'xAI',
}

export function providerLabel(provider: string): string {
  const key = provider.trim().toLowerCase()
  const known = PROVIDER_LABELS[key]
  if (known) return known
  return key.replace(/(^|[-_\s])([a-z0-9])/g, (_match, separator: string, char: string) =>
    `${separator === '-' || separator === '_' ? ' ' : separator}${char.toUpperCase()}`
  )
}

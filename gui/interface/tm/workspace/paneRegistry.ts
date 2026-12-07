import { uiState } from '../uiState'

export type CustomPaneKind = 'markdown' | 'webview'

export type CustomPaneSpec = {
  id: string
  title: string
  kind: CustomPaneKind
  source: string
}

function isCustomPaneArray(value: unknown): value is CustomPaneSpec[] {
  if (!Array.isArray(value)) return false
  return value.every((entry) => {
    if (!entry || typeof entry !== 'object') return false
    const rec = entry as Record<string, unknown>
    return (
      typeof rec.id === 'string' &&
      rec.id.length > 0 &&
      typeof rec.title === 'string' &&
      rec.title.length > 0 &&
      (rec.kind === 'markdown' || rec.kind === 'webview') &&
      typeof rec.source === 'string'
    )
  })
}

const customPanesState = uiState<CustomPaneSpec[]>('workspaceCustomPanes', [], isCustomPaneArray)

export function isSafeWebviewUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw)
    return parsed.protocol === 'http:' || parsed.protocol === 'https:'
  } catch {
    return false
  }
}

export function useCustomPanes(): readonly CustomPaneSpec[] {
  return customPanesState.use()
}

export function registerCustomPane(spec: CustomPaneSpec) {
  const current = customPanesState.get()
  const next = current.filter((item) => item.id !== spec.id)
  customPanesState.set([...next, spec])
}

export function removeCustomPane(id: string) {
  const current = customPanesState.get()
  customPanesState.set(current.filter((item) => item.id !== id))
}

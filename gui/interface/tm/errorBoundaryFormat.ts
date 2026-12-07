export interface CaughtErrorDetails {
  summary: string
  stack: string | null
  componentStack: string | null
  fullText: string
}

function serializeUnknown(value: unknown): string {
  if (typeof value === 'string') return value.trim()
  if (value === null) return 'null'
  if (value === undefined) return 'undefined'
  if (typeof value === 'object') {
    try {
      const json = JSON.stringify(value, null, 2)
      if (json && json !== '{}') return json
    } catch {}
    const tag = Object.prototype.toString.call(value)
    const keys = Object.keys(value)
    return keys.length ? `${tag} { ${keys.join(', ')} }` : tag
  }
  return String(value)
}

export function formatCaughtError(
  error: unknown,
  componentStack?: string | null,
): CaughtErrorDetails {
  let summary = ''
  let stack: string | null = null

  if (error instanceof Error) {
    const name = error.name?.trim() || 'Error'
    const message = error.message?.trim() || ''
    summary = message ? (name !== 'Error' ? `${name}: ${message}` : message) : name
    if (error.cause !== undefined) {
      const cause = serializeUnknown(error.cause)
      if (cause) summary += `\nCaused by: ${cause}`
    }
    stack = error.stack?.trim() || null
  } else {
    summary = serializeUnknown(error)
  }

  if (!summary) {
    summary = 'Unknown render error (thrown value had no message)'
  }

  const trimmedComponentStack = componentStack?.trim() || null
  const sections = [summary]
  if (stack && stack !== summary) sections.push(`Stack:\n${stack}`)
  if (trimmedComponentStack) sections.push(`Component stack:\n${trimmedComponentStack}`)

  return {
    summary,
    stack: stack && stack !== summary ? stack : null,
    componentStack: trimmedComponentStack,
    fullText: sections.join('\n\n'),
  }
}

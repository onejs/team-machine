import { useEffect, useState } from 'react'
import { style } from 'one'
import { TeamMachineClient, type ApiSearchHit } from '~/features/tm/api'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { column, scrollY } from '~/interface/layout'
import { requestChatAnchor } from './chatAnchor'
import { SidebarEmpty, SidebarRow, SidebarSectionLabel } from './sidebarParts'
import { relativeTime } from './textUtils'

const MIN_QUERY = 3
const DEBOUNCE_MS = 250
const RESULT_LIMIT = 20

const results = style(column, scrollY, { maxHeight: '45%', flexGrow: 0, flexShrink: 0, paddingBottom: 6 })
const retry = style({ cursor: 'pointer', color: 'var(--color12)', fontWeight: '600', fontSize: 12 })

type Search = { query: string; hits: readonly ApiSearchHit[]; state: 'loading' | 'done' | 'error' }

// message text is never in Zero: the daemon's fleet search answers on demand,
// and a result opens its chat at the message.
export function MessageSearchResults({ query, topInset = 0, onOpenSession }: { query: string; topInset?: number; onOpenSession: (id: string) => void }) {
  const connection = useTeamMachineConnectionValue()
  const [search, setSearch] = useState<Search>()
  const [attempt, setAttempt] = useState(0)
  const trimmed = query.trim()
  const enabled = trimmed.length >= MIN_QUERY && connection.status === 'live' && !!connection.url
  useEffect(() => {
    if (!enabled) return
    const controller = new AbortController()
    const timer = setTimeout(() => {
      setSearch((current) => ({ query: trimmed, hits: current?.query === trimmed ? current.hits : [], state: 'loading' }))
      new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
        .search(trimmed, RESULT_LIMIT, { signal: controller.signal })
        .then(
          (response) => setSearch({ query: trimmed, hits: response.hits, state: 'done' }),
          () => {
            if (!controller.signal.aborted) setSearch({ query: trimmed, hits: [], state: 'error' })
          },
        )
    }, DEBOUNCE_MS)
    return () => {
      clearTimeout(timer)
      controller.abort()
    }
  }, [attempt, connection.pin, connection.token, connection.url, enabled, trimmed])
  if (!enabled || search?.query !== trimmed) return null
  const open = (hit: ApiSearchHit) => {
    requestChatAnchor({ sessionId: hit.session_id, seq: hit.seq ?? undefined, tsMs: hit.ts_ms })
    onOpenSession(hit.session_id)
  }
  return (
    <div {...results} style={topInset ? { paddingTop: topInset } : undefined}>
      <SidebarSectionLabel
        title="Messages"
        trailing={search.state === 'error'
          ? <span {...retry} role="button" onClick={() => setAttempt((value) => value + 1)}>Retry</span>
          : undefined}
      />
      {search.state === 'loading' && search.hits.length === 0 ? <SidebarEmpty text="Searching…" /> : null}
      {search.state === 'error' ? <SidebarEmpty text="Message search failed" /> : null}
      {search.state === 'done' && search.hits.length === 0 ? <SidebarEmpty text="No messages match" /> : null}
      {search.hits.map((hit) => (
        <SidebarRow
          key={`${hit.session_id}:${hit.seq ?? hit.ts_ms}`}
          label={hit.title || hit.session_id}
          subtitle={snippet(hit.text, trimmed)}
          trailing={<SidebarEmpty text={relativeTime(hit.ts_ms)} />}
          onPress={() => open(hit)}
        />
      ))}
    </div>
  )
}

// the line around the first matched term, so the reason a row matched shows
function snippet(text: string, query: string): string {
  const flat = text.replace(/\s+/g, ' ').trim()
  const lower = flat.toLowerCase()
  const at = query.toLowerCase().split(/\s+/).map((term) => lower.indexOf(term)).filter((index) => index >= 0).sort((a, b) => a - b)[0] ?? 0
  const start = Math.max(0, at - 24)
  return (start > 0 ? '…' : '') + flat.slice(start, start + 140)
}

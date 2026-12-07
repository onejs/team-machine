const INVISIBLE_TITLE_CHARS_RE = /[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufeff]/g
const PLACEHOLDER_TITLE_RE = /^[.\u2026\u22ef\u22ee\ufe19\u205d\u2022\u00b7\u2219\u22c5\u2807┃|*_—–\-\s]*$/u
const LEADING_SESSION_MARKERS_RE = /^[\s\u25a0\u25aa\u25ab\u25fc\u25fb\u25cf\u25cb\u2022\u00b7\u2219\u22c5]+/u
const SESSION_SLUG_MAX_CHARS = 34

// above the 4096 live session window so large boards never thrash the cache per rebuild.
const SESSION_TITLE_CACHE_MAX = 8192
const cleanSessionLabelCache = new Map<string, string>()
const sessionSlugCache = new Map<string, string | null>()

export function cleanSessionLabel(title: string | null | undefined): string {
  if (!title) return ''
  const cached = cleanSessionLabelCache.get(title)
  if (cached !== undefined) return cached
  const cleaned = title
    .replace(INVISIBLE_TITLE_CHARS_RE, '')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(LEADING_SESSION_MARKERS_RE, '')
    .trim()
  if (cleanSessionLabelCache.size >= SESSION_TITLE_CACHE_MAX) {
    cleanSessionLabelCache.clear()
  }
  cleanSessionLabelCache.set(title, cleaned)
  return cleaned
}

export function isMeaningfulSessionTitle(title: string | null | undefined): title is string {
  const trimmed = cleanSessionLabel(title)
  return !!trimmed && !PLACEHOLDER_TITLE_RE.test(trimmed)
}

export function sessionSlugFromTitle(title: string | null | undefined): string | undefined {
  const cleaned = cleanSessionLabel(title)
  const cached = sessionSlugCache.get(cleaned)
  if (cached !== undefined) return cached ?? undefined
  const slug = buildSessionSlug(cleaned)
  if (sessionSlugCache.size >= SESSION_TITLE_CACHE_MAX) sessionSlugCache.clear()
  sessionSlugCache.set(cleaned, slug ?? null)
  return slug
}

function buildSessionSlug(cleaned: string): string | undefined {
  const lower = cleaned.toLowerCase()
  if (
    lower === '(ready)' ||
    lower === '(no notable activity)' ||
    lower === '(no notable activity yet)' ||
    lower === '(idle)'
  ) {
    return undefined
  }
  const words = lower
    .split(/[^a-z0-9]+/g)
    .filter((word) => word.length >= 2 || /^\d+$/.test(word))
    .slice(0, 5)
  if (words.length < 2) return undefined
  while (words.length > 2 && words.join('-').length > SESSION_SLUG_MAX_CHARS) {
    words.pop()
  }
  let slug = words.join('-')
  if (slug.length > SESSION_SLUG_MAX_CHARS) {
    const hyphens = words.length - 1
    let remaining = SESSION_SLUG_MAX_CHARS - hyphens
    const capped = words.map((word, index) => {
      const slotsLeft = words.length - index
      const take = Math.max(1, Math.min(word.length, remaining - (slotsLeft - 1)))
      remaining -= take
      return word.slice(0, take)
    })
    slug = capped.join('-')
  }
  return slug.length <= SESSION_SLUG_MAX_CHARS && slug.includes('-') ? slug : undefined
}

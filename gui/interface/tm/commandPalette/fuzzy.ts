// local copy of the proposed One v3 fuzzy and list-highlight primitives

export type FuzzyMatch = {
  readonly score: number
  readonly ranges: readonly (readonly [number, number])[]
}

const WORD_BREAK = /[\s/_.:-]/

export function fuzzyMatch(rawQuery: string, text: string): FuzzyMatch | null {
  const query = rawQuery.trim().toLowerCase()
  if (!query) return { score: 0, ranges: [] }
  const lower = text.toLowerCase()

  let qi = 0
  let score = 0
  let run = 0
  const ranges: [number, number][] = []

  for (let ti = 0; ti < lower.length && qi < query.length; ti++) {
    if (lower[ti] === query[qi]) {
      const prev = ti > 0 ? text[ti - 1] : ''
      const boundary =
        ti === 0 ||
        WORD_BREAK.test(prev) ||
        (prev >= 'a' && prev <= 'z' && text[ti] >= 'A' && text[ti] <= 'Z')

      score += 10
      if (ti === 0) score += 24
      else if (boundary) score += 16
      if (run > 0) score += 12 + Math.min(run * 4, 20)
      score -= ti * 0.08

      const last = ranges[ranges.length - 1]
      if (last && last[1] === ti) last[1] = ti + 1
      else ranges.push([ti, ti + 1])

      run++
      qi++
    } else {
      run = 0
    }
  }

  if (qi < query.length) return null
  if (lower === query) score += 80
  else if (lower.startsWith(query)) score += 40
  return { score, ranges }
}

export type FuzzyFilterOptions<T> = {
  text: (item: T) => string
  keywords?: (item: T) => readonly string[] | undefined
  limit?: number
}

export type FuzzyResult<T> = {
  readonly item: T
  readonly score: number
  readonly ranges: readonly (readonly [number, number])[]
}

export function filterFuzzy<T>(
  items: readonly T[],
  query: string,
  options: FuzzyFilterOptions<T>,
): FuzzyResult<T>[] {
  const trimmed = query.trim()
  if (!trimmed) {
    const sliced = options.limit ? items.slice(0, options.limit) : items
    return sliced.map((item) => ({ item, score: 0, ranges: [] }))
  }

  const hits: FuzzyResult<T>[] = []
  for (const item of items) {
    const primary = fuzzyMatch(trimmed, options.text(item))
    let bestScore = primary ? primary.score + 20 : -Infinity
    const ranges = primary ? primary.ranges : []

    const extra = options.keywords?.(item)
    if (extra) {
      for (const word of extra) {
        if (!word) continue
        const match = fuzzyMatch(trimmed, word)
        if (match && match.score > bestScore) {
          bestScore = match.score
        }
      }
    }

    if (bestScore > -Infinity) {
      hits.push({ item, score: bestScore, ranges })
    }
  }

  hits.sort((a, b) => b.score - a.score)
  return options.limit ? hits.slice(0, options.limit) : hits
}

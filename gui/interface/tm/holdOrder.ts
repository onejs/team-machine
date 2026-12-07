// freeze a list's order across re-sorts: keep items in their previously-committed order
// and append genuinely-new ones at the end. a polling re-sort (by recency) otherwise
// slides a row under the user's finger between render and tap — so a tap opens the WRONG
// target (NAV-3 on the home list, FEED-CHATSTYLE-RERANK on the feed). callers re-commit
// the returned order each render and resync to a fresh sort only on a deliberate action
// (pull-to-refresh, returning to the anchor). prevOrder is the last committed key list;
// an empty prevOrder passes the items straight through (the resync / first-render case).
export function holdOrder<T>(items: T[], prevOrder: string[], keyOf: (item: T) => string): T[] {
  if (prevOrder.length === 0) return items
  const prevIndex = new Map(prevOrder.map((key, i) => [key, i] as const))
  const held = items
    .filter((item) => prevIndex.has(keyOf(item)))
    .sort((a, b) => prevIndex.get(keyOf(a))! - prevIndex.get(keyOf(b))!)
  const appended = items.filter((item) => !prevIndex.has(keyOf(item)))
  return held.concat(appended)
}

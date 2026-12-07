import { retainOverviewFamilies, type OverviewCard } from './overviewModel'

const searchText = new WeakMap<OverviewCard, string>()

// keep the path to each match so a result retains its folder and parent. a
// matching parent also includes its children, without changing stored ownership.
export function searchOverview(cards: OverviewCard[], query: string): OverviewCard[] {
  const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean)
  if (!terms.length) return cards
  const matches = new Set<string>()
  for (const card of cards) {
    let text = searchText.get(card)
    if (text === undefined) {
      text = [
        card.sessionId,
        card.title,
        card.session.slug,
        card.projectName,
        card.workspaceLabel,
        card.treeLabel,
        card.agentLabel,
        card.machine?.label,
        card.headline,
        ...card.summary,
      ].join(' ').toLowerCase()
      searchText.set(card, text)
    }
    if (terms.every((term) => text.includes(term))) matches.add(card.sessionId)
  }
  const visible = retainOverviewFamilies(cards, matches)
  return cards.filter((card) => visible.has(card.sessionId))
}

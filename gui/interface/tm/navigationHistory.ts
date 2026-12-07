// tab/session navigation history stack. ref-based (no React state), so it's
// performant — pushes don't re-render anything; the chevron buttons read
// canGoBack/canGoForward via sync external store if needed, or just check on click.
//
// each entry: the tab id that was selected, and the session id within it.
export type NavEntry = {
  tabId: string
  sessionId?: string
}

const MAX_HISTORY = 50

export class NavigationHistory {
  private entries: NavEntry[] = []
  private cursor = -1

  /** push a navigation event. if we're not at the tail, truncate the forward stack. */
  push(entry: NavEntry): void {
    // don't double-push the same entry
    const last = this.entries[this.cursor]
    if (last && last.tabId === entry.tabId && last.sessionId === entry.sessionId) return

    // truncate forward entries
    this.entries = this.entries.slice(0, this.cursor + 1)
    this.entries.push(entry)
    if (this.entries.length > MAX_HISTORY) {
      this.entries.shift()
    }
    this.cursor = this.entries.length - 1
  }

  goBack(): NavEntry | null {
    if (this.cursor <= 0) return null
    this.cursor--
    return this.entries[this.cursor] ?? null
  }

  goForward(): NavEntry | null {
    if (this.cursor >= this.entries.length - 1) return null
    this.cursor++
    return this.entries[this.cursor] ?? null
  }

  canGoBack(): boolean {
    return this.cursor > 0
  }

  canGoForward(): boolean {
    return this.cursor < this.entries.length - 1
  }

  peek(): NavEntry | null {
    return this.entries[this.cursor] ?? null
  }

  /** reset the history (e.g. on reconnection or full state clear) */
  reset(entry?: NavEntry): void {
    this.entries = entry ? [entry] : []
    this.cursor = entry ? 0 : -1
  }

  get length(): number {
    return this.entries.length
  }
}

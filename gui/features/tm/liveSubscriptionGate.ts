export interface LiveSubscriptionGate {
  readonly active: boolean
  subscribe(listener: () => void): () => void
}

export class SubscriptionGate implements LiveSubscriptionGate {
  private _active: boolean
  private listeners = new Set<() => void>()

  constructor(active = true) {
    this._active = active
  }

  get active(): boolean {
    return this._active
  }

  setActive(active: boolean): void {
    if (this._active === active) return
    this._active = active
    if (!active) return
    for (const listener of this.listeners) listener()
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }
}

let pip: { dismiss: () => void; expanded: () => boolean } | undefined

export function registerPipDismiss(dismiss: () => void, expanded: () => boolean) {
  const current = { dismiss, expanded }
  pip = current
  return () => {
    if (pip === current) pip = undefined
  }
}

export function dismissExpandedPipCards() {
  pip?.dismiss()
}

export function isPipExpanded() {
  return pip?.expanded() ?? false
}

// derive a stable accent from the machine identifier without a fixed palette.
function machineHue(seed: string): number {
  let hash = 0
  for (let i = 0; i < seed.length; i++) {
    hash = (hash * 31 + seed.charCodeAt(i)) >>> 0
  }
  return hash % 360
}

export function machineColor(seed: string): string {
  return `hsl(${machineHue(seed)}, 60%, 52%)`
}

// Strong tile + light mark pairing for compact machine badges. This mirrors the
// model chip contract (brand.tile / brand.mark) while keeping the hue derived
// solely from stable machine_id, so colors survive app and daemon restarts.
export function machineTile(seed: string, alpha = 1): string {
  const hue = machineHue(seed)
  return alpha === 1
    ? `hsl(${hue}, 58%, 38%)`
    : `hsla(${hue}, 58%, 38%, ${alpha})`
}

// The letter drawn on the solid (non-wash) machine chip. Wash mode uses color12
// instead: the fade is faint enough that theme foreground stays readable.
export function machineMark(seed: string, dark = true): string {
  const hue = machineHue(seed)
  return dark ? `hsl(${hue}, 65%, 94%)` : `hsl(${hue}, 70%, 26%)`
}

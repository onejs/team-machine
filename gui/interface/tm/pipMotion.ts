import { type Value } from 'one'
import { Values } from 'one/values'

export function pipPullProgress(pullY: Value<number>) {
  const { exp, max, multiply, subtract } = Values
  return subtract(1, exp(multiply(max(pullY, 0), -1 / 108)))
}

export function pipPoof(progress: Value<number>) {
  const { clamp, multiply, subtract } = Values
  // drop first, then fade out over the final ~60% so the card visibly falls before disappearing.
  const drop = multiply(multiply(progress, progress), 92)
  const opacity = clamp(multiply(subtract(1, progress), 1 / 0.6), 0, 1)
  return {
    drop,
    expansion: multiply(multiply(progress, progress), -0.05),
    opacity,
    blur: {
      opacity: multiply(progress, 0),
    },
  }
}

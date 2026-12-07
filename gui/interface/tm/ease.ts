import { Values } from 'one/values'

// reanimated's withTiming curve, which the app's motion was tuned against
export const ease = (to: number, duration: number) =>
  Values.timing(to, { duration, easing: [0.455, 0.03, 0.515, 0.955] })

// the chat's settling spring: critically damped with a ~0.42s response, so it
// glides into place without overshoot. a spring that takes over keeps the
// running speed.
export const settle = (to: number, velocity = 0) =>
  Values.spring(to, { stiffness: 225, damping: 30, mass: 1, velocity })

export type LinearGradientProps = {
  colors: readonly string[]
  locations?: readonly number[]
  start?: Readonly<{ x: number; y: number }>
  end?: Readonly<{ x: number; y: number }>
  pointerEvents?: 'auto' | 'none'
}

// a skin input: a plain value, or a live value the skin reads each frame
type SkinValue = string | number | boolean | { get(): string | number | boolean | undefined; subscribe(listener: () => void): () => void }

// a glass material behind a control's content, which a native skin can paint
export type SkinnedGlassProps = {
  radius: number
  variant?: 'regular' | 'clear'
  interactive?: boolean
  skin?: string
  skinState?: Record<string, SkinValue | undefined>
}

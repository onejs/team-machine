import { Skinned, useSkin } from 'one/skin'
import { Glass } from '~/ui/Glass'
import type { SkinnedGlassProps } from './SkinnedGlass.types'

// the web's glass filling its parent; a skin with its own material for this part paints it
// in the glass's place, as on ios
export function SkinnedGlass({ radius, variant = 'regular', interactive, skin, skinState }: SkinnedGlassProps) {
  const parts = useSkin()?.parts
  if (skin && parts?.[skin]) return <Skinned skin={skin} state={skinState} style={FILL} />
  return <Glass radius={radius} variant={variant} interactive={interactive} style={FILL} />
}

const FILL = { position: 'absolute', inset: 0, zIndex: -1, pointerEvents: 'none' } as const

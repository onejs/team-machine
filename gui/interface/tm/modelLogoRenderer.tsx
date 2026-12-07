import { memo, type ComponentType } from 'react'
import type { ModelLogoFillRule, ModelLogoProps } from './modelLogoContract'

// optical: a sparse mark (Gemini's thin-pointed sparkle) draws larger than its box
// so it carries the same visual weight as the solid marks beside it
export function makeModelLogo(
  path: string,
  fillRule: ModelLogoFillRule = 'nonzero',
  optical = 1,
): ComponentType<ModelLogoProps> {
  return memo(function ModelLogo({ size = 24, color = 'color' }: ModelLogoProps) {
    const token = color.replace(/^\$/, '')
    const paint = color.startsWith('$') || /^color(?:[0-9]+)?$/.test(token)
      ? `var(--${token})`
      : color
    const drawn = size * optical
    const inset = (size - drawn) / 2
    return (
      <svg
        width={drawn}
        height={drawn}
        viewBox="0 0 24 24"
        style={{ color: paint, flexShrink: 0, ...(optical !== 1 && { margin: inset }) }}
        aria-hidden
      >
        <path d={path} fill="currentColor" fillRule={fillRule} />
      </svg>
    )
  })
}

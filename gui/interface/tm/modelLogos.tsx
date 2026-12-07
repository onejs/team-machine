import { Bot, Terminal } from '~/interface/icons/lucide'
import { memo } from 'react'
import { style } from 'one'
import { column, text } from '~/interface/layout'
import { makeModelLogo } from './modelLogoRenderer'
import {
  CLAUDE_PATH,
  DEEPSEEK_PATH,
  GEMINI_PATH,
  GROK_PATH,
  META_PATH,
  MISTRAL_PATH,
  OPENAI_PATH,
  OPENCODE_PATH,
  PI_PATH,
  XAI_PATH,
  harnessBrand,
  harnessInitials,
  type Harness,
} from './modelLogoData'

export {
  CLAUDE_PATH,
  DEEPSEEK_PATH,
  GEMINI_PATH,
  GROK_PATH,
  HARNESS_FALLBACK_PALETTE,
  META_PATH,
  MISTRAL_PATH,
  OPENAI_PATH,
  OPENCODE_PATH,
  PI_PATH,
  XAI_PATH,
  fallbackHarnessColor,
  harnessBrand,
  harnessInitials,
  harnessLogoPath,
  harnessLogoSvg,
  type Harness,
  type HarnessBrand,
} from './modelLogoData'

const initialsBadge = style(column, { alignItems: 'center', justifyContent: 'center', flexShrink: 0 })

const initialsText = style(text, {
  fontFamily: 'var(--f-family)',
  fontWeight: '800',
  textAlign: 'center',
  userSelect: 'none',
})

const harnessTile = style(column, { alignItems: 'center', justifyContent: 'center', flexShrink: 0 })
const plainHarnessTile = style(harnessTile, { backgroundColor: 'var(--color3)' })

// official product logos for the harnesses that have a recognizable mark, so an
// agent session reads as Claude, Codex, Gemini/AGY, OpenCode, Pi, or Grok at a glance instead
// of a generic robot. shell keeps a terminal glyph and unknown harnesses render a
// clean typographic initials badge tinted with their brand/fallback color.
// path data + the webview string helper live in modelLogoData.ts (renderer-free — see the note there).
//
export const ClaudeLogo = makeModelLogo(CLAUDE_PATH)
export const CodexLogo = makeModelLogo(OPENAI_PATH)
export const DeepSeekLogo = makeModelLogo(DEEPSEEK_PATH)
export const GeminiLogo = makeModelLogo(GEMINI_PATH, 'nonzero', 1.2)
export const OpenCodeLogo = makeModelLogo(OPENCODE_PATH)
export const PiLogo = makeModelLogo(PI_PATH, 'evenodd')
export const XaiLogo = makeModelLogo(XAI_PATH)
export const MetaLogo = makeModelLogo(META_PATH)
export const MistralLogo = makeModelLogo(MISTRAL_PATH, 'evenodd')

// Clean typographic badge for arbitrary or custom harnesses that have no dedicated SVG mark.
export const HarnessInitialsBadge = memo(function HarnessInitialsBadge({
  harness,
  size = 12,
  color = 'color10',
  singleLetter = false,
}: {
  harness: Harness
  size?: number
  color?: string
  singleLetter?: boolean
}) {
  let initials = harnessInitials(harness)
  if (singleLetter && initials.length > 1) {
    initials = initials.charAt(0)
  }
  const dim = Number(size ?? 12)
  const fontSize = Math.max(3.5, Math.round(dim * (initials.length > 1 ? 0.6 : 0.72)))
  const token = color.replace(/^\$/, '')
  const paint = color.startsWith('$') || /^[a-zA-Z0-9_-]+$/.test(token) ? `var(--${token})` : color
  return (
    <div {...initialsBadge} style={{ width: dim, height: dim }} aria-label={`Harness ${harness ?? 'agent'}`}>
      <span
        {...initialsText}
        style={{
          color: paint,
          fontSize,
          lineHeight: `${dim}px`,
          letterSpacing: initials.length > 1 ? -0.5 : 0,
        }}
      >
        {initials}
      </span>
    </div>
  )
})

// the harness chip used in session rows + tabs. known harnesses get their
// product mark; shell gets the terminal glyph; unknown harnesses get a clean
// initials badge with their brand/fallback color.
export const HarnessLogo = memo(function HarnessLogo({
  harness,
  size = 12,
  color = 'color10',
  fallback = 'badge',
  singleLetter = false,
}: {
  harness: Harness
  size?: number
  // uses the same color tokens as the icon set.
  color?: string
  fallback?: 'badge' | 'bot'
  singleLetter?: boolean
}) {
  if (!harness?.trim()) {
    return <Bot size={size} color={color} />
  }

  const key = harness.trim().toLowerCase()
  switch (key) {
    case 'claude':
    case 'anthropic':
      return <ClaudeLogo size={size} color={color} />
    case 'codex':
    case 'openai':
    case 'chatgpt':
      return <CodexLogo size={size} color={color} />
    case 'deepseek':
      return <DeepSeekLogo size={size} color={color} />
    case 'gemini':
    case 'agy':
    case 'antigravity':
    case 'google':
      return <GeminiLogo size={size} color={color} />
    case 'opencode':
    case 'open-code':
      return <OpenCodeLogo size={size} color={color} />
    case 'pi':
    case 'inflection':
      return <PiLogo size={size} color={color} />
    case 'grok':
    case 'xai':
      return <XaiLogo size={size} color={color} />
    case 'meta':
    case 'llama':
    case 'muse':
      return <MetaLogo size={size} color={color} />
    case 'mistral':
      return <MistralLogo size={size} color={color} />
    case 'shell':
    case 'terminal':
      return <Terminal size={size} color={color} />
    default: {
      if (key.includes('gemini') || key.includes('agy') || key.includes('antigravity')) {
        return <GeminiLogo size={size} color={color} />
      }
      if (key.includes('claude') || key.includes('anthropic')) {
        return <ClaudeLogo size={size} color={color} />
      }
      if (key.includes('codex') || key.includes('openai')) {
        return <CodexLogo size={size} color={color} />
      }
      if (key.includes('deepseek')) {
        return <DeepSeekLogo size={size} color={color} />
      }
      if (key.includes('xai') || key.includes('grok')) {
        return <XaiLogo size={size} color={color} />
      }
      if (key.includes('meta') || key.includes('llama') || key.includes('muse')) {
        return <MetaLogo size={size} color={color} />
      }
      if (key.includes('mistral')) {
        return <MistralLogo size={size} color={color} />
      }
      if (fallback === 'bot') {
        return <Bot size={size} color={color} />
      }
      return <HarnessInitialsBadge harness={harness} size={size} color={color} singleLetter={singleLetter} />
    }
  }
})

// Branded tile/chip treatment carrying the background plate and the foreground glyph.
export const HarnessTile = memo(function HarnessTile({
  harness,
  size = 32,
  iconSize,
  radius,
}: {
  harness?: Harness
  size?: number
  iconSize?: number
  radius?: number
}) {
  const brand = harnessBrand(harness)
  return (
    <div
      {...(brand ? harnessTile : plainHarnessTile)}
      style={{
        width: size,
        height: size,
        borderRadius: radius ?? size * 0.28,
        backgroundColor: brand?.tile,
      }}
    >
      <HarnessLogo
        harness={harness}
        size={iconSize ?? Math.round(size * 0.5)}
        color={brand ? brand.mark : 'color10'}
      />
    </div>
  )
})


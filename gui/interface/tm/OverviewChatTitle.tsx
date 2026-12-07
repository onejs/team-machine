import { One, style, systemColor, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { macOS } from 'one/macos'
import { Skinned } from 'one/skin'
import { Clock, RefreshCw, TriangleAlert } from '~/interface/icons/lucide'
import { HandWavingIcon } from '~/interface/icons/phosphor/HandWavingIcon'
import { singleLine, text } from '~/interface/layout'
import type { AttentionKind } from './needsAttention'

const chatTitle = style(text, singleLine, {
  minWidth: 0, flex: 1, fontFamily: 'var(--f-family)', color: 'var(--sidebar-row-title, var(--color12))',
})

// a title style at one size, built once where the row defines its sizes
export function overviewTitleStyle(size: Parameters<typeof style>[0]) {
  return style(chatTitle, size)
}

export type OverviewChatTitleProps = {
  text: string
  icon?: string
  // the chat needs the person, marked in place of the Needs attention section
  attention?: AttentionKind
  // in-place handoff currently switching this chat to a replacement run
  handingOff?: boolean
  // from overviewTitleStyle
  font: ReturnType<typeof style>
  fontWeight: '400' | '600'
  opacity?: number
}

export function AttentionMarkIcon({ kind, size }: { kind: AttentionKind; size: number }) {
  if (kind === 'limit') {
    if (One.platform === 'ios') {
      return (
        <iOS.Image
          systemName="clock.badge.exclamationmark.fill"
          style={{ width: size, height: size, flexShrink: 0 }}
          swiftStyle={{
            fontSize: size * 0.8,
            foregroundStyle: systemColor.systemRed,
            frameWithWidthAndHeightAndAlignment: { width: size, height: size, alignment: 'center' },
          }}
        />
      )
    }
    return <Clock size={size} color="red10" style={{ flexShrink: 0 }} />
  }
  if (kind === 'error') {
    if (One.platform === 'ios') {
      return (
        <iOS.Image
          systemName="exclamationmark.triangle.fill"
          style={{ width: size, height: size, flexShrink: 0 }}
          swiftStyle={{
            fontSize: size * 0.8,
            foregroundStyle: systemColor.systemRed,
            frameWithWidthAndHeightAndAlignment: { width: size, height: size, alignment: 'center' },
          }}
        />
      )
    }
    return <TriangleAlert size={size} color="red10" style={{ flexShrink: 0 }} />
  }
  return <HandWavingIcon size={size} color="orange10" />
}

function HandoffMarkIcon({ size }: { size: number }) {
  if (One.platform === 'ios') {
    return (
      <iOS.Image
        systemName="arrow.2.circlepath"
        style={{ width: size, height: size, flexShrink: 0 }}
        swiftStyle={{
          fontSize: size * 0.78,
          foregroundStyle: systemColor.secondaryLabel,
          frameWithWidthAndHeightAndAlignment: { width: size, height: size, alignment: 'center' },
        }}
      />
    )
  }
  return <RefreshCw size={size - 1} color="color9" style={{ flexShrink: 0 }} />
}

export function OverviewChatTitle({ text, icon, attention, handingOff, font, fontWeight, opacity }: OverviewChatTitleProps) {
  // a native list fades the ink rather than the layer
  const dimInk = One.platform === 'ios' && opacity !== undefined && opacity < 1
  return (
    <>
      {handingOff ? <HandoffMarkIcon size={WAVE_SIZE} /> : attention ? <AttentionMarkIcon kind={attention} size={WAVE_SIZE} /> : null}
      {!handingOff && icon ? <OverviewProfileIcon icon={icon} title={text} /> : null}
      <Skinned
        as="span"
        skin="overview.title"
        {...font}
        style={{
          fontWeight,
          color: dimInk ? `color-mix(in srgb, var(--color12) ${opacity * 100}%, transparent)` : undefined,
          opacity: dimInk ? undefined : opacity,
        }}
      >
        {text}
      </Skinned>
    </>
  )
}

// sized to each platform's row title
const WAVE_SIZE = One.platform === 'ios' ? 17 : 13

const profileAvatar = style({ flexShrink: 0, objectFit: 'cover' })
const profileGlyph = style({ flexShrink: 0, textAlign: 'center' })

export function OverviewProfileIcon({ icon, title, size = 16, radius = size / 2 }: { icon: string; title: string; size?: number; radius?: number }) {
  const fontSize = size === 16 ? 13 : Math.round(size * 0.55)
  if (/^https?:\/\//i.test(icon)) return <img {...profileAvatar} src={icon} alt="" style={{ width: size, height: size, borderRadius: radius }} />
  const glyphStyle = { width: size, fontSize }
  if (/^\p{Extended_Pictographic}/u.test(icon)) return <span {...profileGlyph} style={glyphStyle} aria-hidden>{icon}</span>
  const systemName = icon as SFSymbolName
  if (One.platform === 'ios') {
    return <iOS.Image systemName={systemName} style={{ width: size, height: size, flexShrink: 0 }} swiftStyle={{ fontSize }} />
  }
  if (One.platform === 'macos') {
    return <macOS.Image systemName={systemName} size={size} />
  }
  return <span {...profileGlyph} style={glyphStyle} aria-hidden>{title.slice(0, 1)}</span>
}

import { IS_MOBILE } from '~/features/tm/platform'
import { One, style, useSafeAreaInsets } from 'one'
import { memo, useCallback, useEffect, useState, type ReactNode } from 'react'
import { Bell, TriangleAlert } from '~/interface/icons/lucide'
import { Glass } from '~/ui/Glass'
import { column, row, singleLine, textSize } from '~/interface/layout'
import './mobile-alert-chip.css'
import { openMobileChat } from './openMobileChat'


const alertChipViewport = style(column, {
  position: 'absolute',
  left: 10,
  zIndex: 100,
  pointerEvents: 'none',
})

const alertChipPresence = style({ pointerEvents: 'auto' })

const alertChipGlass = { minWidth: 72, maxWidth: 220, paddingInline: 10, paddingBlock: 5 }

const alertChipText = style(column, { flexShrink: 1, justifyContent: 'center' })

const mobileAlertChipButton = style(row, {
  position: 'relative',
  alignItems: 'center',
  gap: 6,
  userSelect: 'none',
  '--one-hit-slop': 8,
})

const mobileAlertChipTitle = style(textSize[4], singleLine, {
  fontSize: 12,
  lineHeight: '15px',
  fontWeight: '700',
  color: 'var(--color12)',
})

const mobileAlertChipSubtitle = style(textSize[4], singleLine, {
  fontSize: 10,
  lineHeight: '13px',
  color: 'var(--color10)',
})

export type MobileAlertChipOptions = {
  title: string
  message?: string
  tier?: 'strong' | 'subtle'
  origin?: string
  sessionId?: string | null
  durationMs?: number
  onPress?: () => void
}

type AlertChipItem = {
  id: string
  title: string
  message?: string
  tier?: 'strong' | 'subtle'
  origin?: string
  sessionId?: string | null
  durationMs: number
  onPress?: () => void
}

let currentChip: AlertChipItem | null = null
const listeners = new Set<(chip: AlertChipItem | null) => void>()
let dismissTimer: ReturnType<typeof setTimeout> | null = null

function notifyListeners() {
  for (const listener of listeners) {
    listener(currentChip)
  }
}

export function showMobileAlertChip(options: MobileAlertChipOptions): void {
  if (!IS_MOBILE) return
  if (dismissTimer) {
    clearTimeout(dismissTimer)
    dismissTimer = null
  }
  const durationMs = options.durationMs ?? (options.tier === 'strong' ? 8_000 : 4_000)
  const id = String(Date.now())
  currentChip = {
    id,
    title: options.title,
    message: options.message,
    tier: options.tier,
    origin: options.origin,
    sessionId: options.sessionId,
    durationMs,
    onPress: options.onPress,
  }
  notifyListeners()

  dismissTimer = setTimeout(() => {
    if (currentChip?.id === id) {
      currentChip = null
      notifyListeners()
    }
  }, durationMs)
}

export function hideMobileAlertChip(id?: string): void {
  if (!IS_MOBILE) return
  if (id && currentChip?.id !== id) return
  if (dismissTimer) {
    clearTimeout(dismissTimer)
    dismissTimer = null
  }
  currentChip = null
  notifyListeners()
}

export function MobileAlertChipViewport(): ReactNode {
  if (!IS_MOBILE) return null
  return <MobileAlertChipViewportContent />
}

const MobileAlertChipViewportContent = memo(function MobileAlertChipViewportContent() {
  const [chip, setChip] = useState<AlertChipItem | null>(() => currentChip)
  // the last chip stays mounted while it fades out
  const [shown, setShown] = useState<AlertChipItem | null>(() => currentChip)

  useEffect(() => {
    const handleUpdate = (next: AlertChipItem | null) => {
      setChip(next)
      if (next) setShown(next)
    }
    listeners.add(handleUpdate)
    return () => {
      listeners.delete(handleUpdate)
    }
  }, [])

  const handlePress = useCallback(() => {
    if (!chip) return
    void One.Haptics.selection()
    if (chip.onPress) {
      chip.onPress()
    } else if (chip.sessionId) {
      void openMobileChat(chip.sessionId)
    }
    hideMobileAlertChip(chip.id)
  }, [chip])

  if (!shown) return null

  return <MobileAlertChipVisible chip={chip} shown={shown} onPress={handlePress} />
})

const MobileAlertChipVisible = memo(function MobileAlertChipVisible({
  chip,
  shown,
  onPress,
}: {
  chip: AlertChipItem | null
  shown: AlertChipItem
  onPress: () => void
}) {
  const insets = useSafeAreaInsets()
  const effectiveTopInset = Math.max(16, insets.top)
  const isStrong = shown.tier === 'strong'
  const metaText = shown.origin ? `from ${shown.origin}` : ''
  const subtitle = [shown.message, metaText].filter(Boolean).join(', ')
  const accessibilityLabel = `${shown.title}${subtitle ? `, ${subtitle}` : ''}. ${shown.sessionId ? 'Tap to open session' : 'Alert notification'}`

  return (
    <div {...alertChipViewport} style={{ top: effectiveTopInset }}>
      <div key={shown.id} className={`tm-alert-chip ${alertChipPresence.className}`} data-open={chip ? '' : undefined}>
        <Glass radius={999} interactive style={alertChipGlass}>
          <div
            {...mobileAlertChipButton}
            data-testid="mobile-alert-chip"
            onClick={onPress}
            role="button"
            aria-label={accessibilityLabel}
          >
            {isStrong ? (
              <TriangleAlert size={13} color="yellow10" />
            ) : (
              <Bell size={13} color="color11" />
            )}
            <div {...alertChipText}>
              <span {...mobileAlertChipTitle} data-testid="mobile-alert-chip-title">
                {shown.title}
              </span>
              {subtitle ? (
                <span {...mobileAlertChipSubtitle} data-testid="mobile-alert-chip-subtitle">
                  {subtitle}
                </span>
              ) : null}
            </div>
          </div>
        </Glass>
      </div>
    </div>
  )
})

import { useEffect, useState } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import { copyText } from '../platform/siteActions'
import { column, fill, row, scrollY, textSize } from '~/interface/layout'
import type { CaughtErrorDetails } from './errorBoundaryFormat'

const page = style(column, fill, {
  backgroundColor: 'var(--color1)',
})

const content = style(column, {
  gap: 'var(--c-space-4)',
  padding: 'var(--c-space-6)',
  maxWidth: 760,
  width: '100%',
  marginLeft: 'auto',
  marginRight: 'auto',
})

const title = style(textSize[7], {
  fontWeight: '800',
  color: 'var(--color12)',
})

const actions = style(row, {
  gap: 'var(--c-space-2)',
  flexWrap: 'wrap',
})

const button = style(column, {
  height: 36,
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 'var(--c-radius-3)',
  backgroundColor: { default: 'var(--color3)', hover: 'var(--color4)' },
})

const primaryButton = style(button, {
  backgroundColor: { default: 'var(--accent9)', hover: 'var(--accent10)' },
})

const buttonText = style(textSize[3], { fontWeight: '700' })

const section = style(column, {
  gap: 'var(--c-space-2)',
})

const sectionLabel = style(textSize[2], {
  fontWeight: '600',
  color: 'var(--color9)',
  textTransform: 'uppercase',
  letterSpacing: '0.04em',
})

const detailsBox = style(column, {
  padding: 'var(--c-space-3)',
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: 'var(--color2)',
  borderWidth: 1,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
})

const errorMessage = style(textSize[4], {
  userSelect: 'text',
  fontFamily: 'var(--f-family-mono)',
  fontSize: 13,
  lineHeight: '20px',
  color: 'var(--red10)',
})

const errorTrace = style(textSize[3], {
  userSelect: 'text',
  fontFamily: 'var(--f-family-mono)',
  fontSize: 11,
  lineHeight: '17px',
  color: 'var(--color10)',
})

export interface AppErrorBoundaryViewProps {
  details: CaughtErrorDetails
  onReset: () => void
  onReload: () => void
}

export function AppErrorBoundaryView({
  details,
  onReset,
  onReload,
}: AppErrorBoundaryViewProps) {
  const [copied, setCopied] = useState(false)

  useEffect(() => {
    if (!copied) return
    const timer = setTimeout(() => setCopied(false), 2000)
    return () => clearTimeout(timer)
  }, [copied])

  const onCopy = () => {
    void copyText(details.fullText)
    setCopied(true)
  }

  return (
    <div {...page} data-testid="app-error-boundary">
      <div {...scrollY}>
        <div {...content}>
          <span {...title}>Something broke</span>
          <div {...actions}>
            <ActionButton testID="app-error-try-again" label="Try again" primary onPress={onReset} />
            <ActionButton testID="app-error-copy" label={copied ? 'Copied' : 'Copy error'} onPress={onCopy} />
            <ActionButton testID="app-error-reload" label="Reload" onPress={onReload} />
          </div>
          <div {...section}>
            <span {...sectionLabel}>Error</span>
            <div {...detailsBox}>
              <span {...errorMessage}>{details.summary}</span>
            </div>
          </div>
          {details.stack ? (
            <div {...section}>
              <span {...sectionLabel}>Stack</span>
              <div {...detailsBox}>
                <span {...errorTrace}>{details.stack}</span>
              </div>
            </div>
          ) : null}
          {details.componentStack ? (
            <div {...section}>
              <span {...sectionLabel}>Component</span>
              <div {...detailsBox}>
                <span {...errorTrace}>{details.componentStack}</span>
              </div>
            </div>
          ) : null}
        </div>
      </div>
    </div>
  )
}

function ActionButton({
  label,
  onPress,
  primary,
  testID,
}: {
  label: string
  onPress: () => void
  primary?: boolean
  testID: string
}) {
  return (
    <UI.Button
      {...(primary ? primaryButton : button)}
      data-testid={testID}
      aria-label={label}
      onClick={onPress}
    >
      <span {...buttonText} style={{ color: primary ? 'var(--accent12)' : 'var(--color12)' }}>
        {label}
      </span>
    </UI.Button>
  )
}

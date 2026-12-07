import { useEffect, useState } from 'react'
import { One, systemColor } from 'one'
import { iOS } from 'one/ios'
import type { CaughtErrorDetails } from './errorBoundaryFormat'

const Swift = iOS

const ERROR_SUMMARY = {
  fontDesign: 'monospaced',
  textStyle: 'callout',
  foregroundStyle: systemColor.systemRed,
  textSelection: 'enabled',
} as const

const ERROR_TRACE = {
  fontDesign: 'monospaced',
  fontSize: 12,
  foregroundStyle: systemColor.secondaryLabel,
  textSelection: 'enabled',
} as const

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
    void One.Haptics.selection()
    void One.Clipboard.setString(details.fullText)
    setCopied(true)
  }

  return (
    <Swift.NavigationStack
      style={{ flex: 1 }}
      swiftStyle={{
        navigationTitleWithText: 'Something broke',
        navigationBarTitleDisplayMode: 'large',
      }}
    >
      <Swift.List testID="app-error-boundary" listStyle="insetGrouped" style={{ flex: 1 }}>
        <Swift.Section title="Error">
          <Swift.Text text={details.summary} swiftStyle={ERROR_SUMMARY} />
        </Swift.Section>
        <Swift.Section>
          <Swift.Button
            testID="app-error-try-again"
            label="Try again"
            systemImage="arrow.clockwise"
            onPress={onReset}
          />
          <Swift.Button
            testID="app-error-copy"
            label={copied ? 'Copied' : 'Copy error'}
            systemImage={copied ? 'checkmark' : 'doc.on.doc'}
            onPress={onCopy}
          />
          <Swift.Button
            testID="app-error-reload"
            label="Reload"
            systemImage="arrow.triangle.2.circlepath"
            onPress={onReload}
          />
        </Swift.Section>
        {details.stack ? (
          <Swift.Section title="Stack">
            <Swift.Text text={details.stack} swiftStyle={ERROR_TRACE} />
          </Swift.Section>
        ) : null}
        {details.componentStack ? (
          <Swift.Section title="Component">
            <Swift.Text text={details.componentStack} swiftStyle={ERROR_TRACE} />
          </Swift.Section>
        ) : null}
      </Swift.List>
    </Swift.NavigationStack>
  )
}

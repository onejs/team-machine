import { One, style, systemColor, useRouter, useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { memo, useCallback, useEffect, useRef, useState } from 'react'
import { column, fill, row } from '~/interface/layout'
import { usePipHidden } from '../FloatingPip'
import { HostedSymbol } from '../HostedSymbol.native'
import { showMiniToast } from './MiniToast'
import { shareContent } from '~/interface/platform/shareContent'
import { INSTALL_AND_CONNECT_COMMAND } from '../installCommand'
import { supportPurchasable } from '~/features/tm/support/supportState'
import type { OnboardingStep, OnboardingViewProps } from './OnboardingView'
import logo from '../../../assets/ios.xcassets/TeamMachineLogo.imageset/logo-tm.png?url'
import stack from '../../../assets/support/stack.webp?url'
import mug from '../../../assets/support/mug.webp?url'

export type { OnboardingStep, OnboardingViewProps }

const Swift = iOS

const STEPS: readonly OnboardingStep[] = supportPurchasable
  ? ['welcome', 'connect', 'support']
  : ['welcome', 'connect']

export const OnboardingView = memo(function OnboardingView({
  initialStep = 'welcome',
  onScanQr,
  onManualConnect,
  onExploreDemo,
  onReady,
}: OnboardingViewProps) {
  const insets = useSafeAreaInsets()
  const router = useRouter()
  const [step, setStep] = useState<OnboardingStep>(
    STEPS.includes(initialStep) ? initialStep : 'welcome',
  )
  const [copied, setCopied] = useState(false)
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  usePipHidden(true)

  useEffect(() => {
    setStep(STEPS.includes(initialStep) ? initialStep : 'welcome')
  }, [initialStep])

  // hide the native launch splash once the first onboarding frame commits.
  useEffect(() => {
    if (!onReady) return
    let second = 0
    const first = requestAnimationFrame(() => {
      second = requestAnimationFrame(() => onReady())
    })
    return () => {
      cancelAnimationFrame(first)
      cancelAnimationFrame(second)
    }
  }, [onReady])

  useEffect(() => () => {
    if (copyTimerRef.current) clearTimeout(copyTimerRef.current)
  }, [])

  const selectStep = useCallback((next: string) => {
    if (!STEPS.includes(next as OnboardingStep)) return
    if (next !== step) void One.Haptics.selection()
    setStep(next as OnboardingStep)
  }, [step])

  const advanceStep = useCallback(() => {
    const next = STEPS[STEPS.indexOf(step) + 1]
    if (!next) return
    void One.Haptics.selection()
    setStep(next)
  }, [step])

  const copyInstall = useCallback(() => {
    void One.Clipboard.setString(INSTALL_AND_CONNECT_COMMAND)
    void One.Haptics.notification('success')
    setCopied(true)
    showMiniToast('Copied setup command')
    if (copyTimerRef.current) clearTimeout(copyTimerRef.current)
    copyTimerRef.current = setTimeout(() => setCopied(false), 1800)
  }, [])

  const sendToMac = useCallback(() => {
    void One.Haptics.selection()
    void shareContent({ message: INSTALL_AND_CONNECT_COMMAND }).catch((error) => {
      showMiniToast(`Share failed: ${error instanceof Error ? error.message : String(error)}`)
    })
  }, [])

  const stepIndex = STEPS.indexOf(step)

  return (
    <div
      {...screen}
      data-testid="mobile-onboarding-screen"
      style={{ paddingBottom: Math.max(insets.bottom, 16) + 12 }}
    >
      <Swift.Pager
        testID="onboarding-pager"
        selection={step}
        onSelectionChange={selectStep}
        indexDisplayMode="never"
        style={PAGER_STYLE}
      >
        <Swift.Page id="welcome" testID="onboarding-page-welcome">
          <div {...page}>
            <div {...heroWrap} style={{ paddingTop: insets.top + 24 }}>
              <img {...heroImage} src={stack} alt="Team Machine on Mac and iPhone" />
              <div {...heroFade} />
            </div>
            <div {...pageCopy}>
              <img {...brandMark} src={logo} alt="" />
              <span {...titleText}>Team Machine</span>
              <span {...leadText}>
                Run Claude Code, Codex and six other coding agents on your Mac, and steer them from your iPhone.
              </span>
            </div>
          </div>
        </Swift.Page>

        <Swift.Page id="connect" testID="onboarding-page-connect">
          <div {...page} style={{ paddingTop: insets.top + 24 }}>
            <div {...pageCopy}>
              <span {...titleText}>Connect your Mac</span>
              <span {...leadText}>Run this in Terminal on your Mac, then scan the QR code it prints.</span>
              <UI.Button
                {...commandRow}
                data-testid="onboarding-copy-install"
                aria-label={`Copy setup command: ${INSTALL_AND_CONNECT_COMMAND}`}
                onClick={copyInstall}
              >
                <span {...commandCode}>{INSTALL_AND_CONNECT_COMMAND}</span>
                <HostedSymbol
                  name={copied ? 'checkmark' : 'doc.on.doc'}
                  size={16}
                  weight="semibold"
                  color={copied ? systemColor.systemGreen : DIM}
                  box={24}
                />
              </UI.Button>
              <div {...linkRow}>
                <Swift.Button
                  testID="onboarding-send-to-mac"
                  label="Send to Mac"
                  systemImage="square.and.arrow.up"
                  swiftStyle={LINK_BUTTON}
                  onPress={sendToMac}
                />
              </div>
            </div>
            <div {...connectActions}>
              <Swift.Button testID="onboarding-scan-qr" style={FULL_WIDTH} swiftStyle={PRIMARY_BUTTON} onPress={onScanQr}>
                <Swift.HStack spacing={8} swiftStyle={FULL_WIDTH_LABEL}>
                  <Swift.Image systemName="qrcode.viewfinder" swiftStyle={BUTTON_ICON} />
                  <Swift.Text text="Scan QR Code" swiftStyle={BUTTON_TEXT} />
                </Swift.HStack>
              </Swift.Button>
              <Swift.Button
                testID="onboarding-manual-connect"
                style={FULL_WIDTH}
                swiftStyle={SECONDARY_BUTTON}
                onPress={onManualConnect}
              >
                <Swift.HStack spacing={8} swiftStyle={FULL_WIDTH_LABEL}>
                  <Swift.Text text="Enter Address" swiftStyle={BUTTON_TEXT} />
                </Swift.HStack>
              </Swift.Button>
              <Swift.Button
                testID="onboarding-explore-demo"
                style={FULL_WIDTH}
                swiftStyle={TERTIARY_BUTTON}
                onPress={onExploreDemo}
              >
                <Swift.HStack spacing={8} swiftStyle={FULL_WIDTH_LABEL}>
                  <Swift.Text text="Explore Demo" swiftStyle={DEMO_TEXT} />
                </Swift.HStack>
              </Swift.Button>
            </div>
          </div>
        </Swift.Page>

        {supportPurchasable ? (
          <Swift.Page id="support" testID="onboarding-page-support">
            <div {...page} style={{ paddingTop: insets.top + 24 }}>
              <div {...supportStage}>
                <img {...mugImage} src={mug} alt="A Team Machine mug of coffee" data-testid="onboarding-support-mug" />
              </div>
              <div {...pageCopy}>
                <span {...titleText}>Support my work</span>
                <span {...leadText}>
                  Team Machine is free and open source. Supporters get the Hardware, Retro Timeline and Y2K skins, custom app icons, a supporter badge and priority on their reports.
                </span>
              </div>
            </div>
          </Swift.Page>
        ) : null}
      </Swift.Pager>

      <div {...footerBar}>
        <div {...dotsRow} role="tablist" aria-label="Onboarding steps">
          {STEPS.map((id, index) => (
            <UI.Button
              key={id}
              {...dotHit}
              data-testid={`onboarding-dot-${id}`}
              aria-label={`Step ${index + 1} of ${STEPS.length}`}
              aria-selected={index === stepIndex}
              onClick={() => selectStep(id)}
            >
              <div {...(index === stepIndex ? dotActive : dotInactive)} />
            </UI.Button>
          ))}
        </div>
        {step === 'welcome' ? (
          <Swift.Button testID="onboarding-continue" style={FULL_WIDTH} swiftStyle={PRIMARY_BUTTON} onPress={advanceStep}>
            <Swift.HStack spacing={8} swiftStyle={FULL_WIDTH_LABEL}>
              <Swift.Text text="Continue" swiftStyle={BUTTON_TEXT} />
            </Swift.HStack>
          </Swift.Button>
        ) : supportPurchasable && step === 'support' ? (
          <Swift.Button
            testID="onboarding-support"
            style={FULL_WIDTH}
            swiftStyle={PRIMARY_BUTTON}
            onPress={() => router.push('/settings/support')}
          >
            <Swift.HStack spacing={8} swiftStyle={FULL_WIDTH_LABEL}>
              <Swift.Text text="Support my work" swiftStyle={BUTTON_TEXT} />
            </Swift.HStack>
          </Swift.Button>
        ) : null}
      </div>
    </div>
  )
})

const PAGER_STYLE = { flex: 1, width: '100%' } as const
const FULL_WIDTH = { width: '100%' } as const

// the onboarding is always dark, like the website it borrows from.
const GROUND = '#0b0c0e'
const DIM = 'rgba(235, 235, 245, 0.6)'
const DARK = { environmentColorScheme: 'dark' } as const

const LINK_BUTTON = {
  ...DARK,
  buttonStyle: 'plain',
  controlSize: 'regular',
  foregroundStyle: systemColor.systemBlue,
} as const

const PRIMARY_BUTTON = {
  ...DARK,
  buttonStyle: 'borderedProminent',
  controlSize: 'large',
  tint: systemColor.systemBlue,
} as const

const SECONDARY_BUTTON = {
  ...DARK,
  buttonStyle: 'bordered',
  controlSize: 'large',
} as const

const TERTIARY_BUTTON = {
  ...DARK,
  buttonStyle: 'plain',
  controlSize: 'large',
} as const

const FULL_WIDTH_LABEL = {
  frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
    minWidth: null,
    idealWidth: null,
    maxWidth: Infinity,
    minHeight: null,
    idealHeight: null,
    maxHeight: null,
    alignment: 'center',
  },
} as const

const BUTTON_ICON = { fontSize: 16, fontWeight: 'semibold' } as const
const BUTTON_TEXT = { fontSize: 17, fontWeight: 'semibold' } as const
const DEMO_TEXT = { fontSize: 17, fontWeight: 'medium', foregroundStyle: DIM } as const

const screen = style(column, fill, { backgroundColor: GROUND })

// the native page insets its content by the bottom safe area, which the footer already clears.
const page = style(column, fill, { width: '100%', justifyContent: 'flex-end', paddingBottom: 44 })

// the stack sits on the copy and loses its top first when the page is short.
const heroWrap = style(column, fill, { position: 'relative', width: '100%', minHeight: 0, overflow: 'hidden' })

const heroImage = style({ position: 'absolute', left: '-13%', bottom: 0, width: '116%', aspectRatio: 1206 / 910 })

const heroFade = style({
  position: 'absolute',
  left: 0,
  right: 0,
  bottom: 0,
  height: 120,
  backgroundImage: `linear-gradient(to bottom, rgba(11, 12, 14, 0), ${GROUND})`,
})

const pageCopy = style(column, { width: '100%', flexShrink: 0, paddingLeft: 24, paddingRight: 24, gap: 12 })

const brandMark = style({ display: 'block', width: 40, height: 26, objectFit: 'contain', marginBottom: 4 })

const titleText = style({
  fontFamily: 'var(--f-family)',
  fontSize: 34,
  lineHeight: '41px',
  fontWeight: '700',
  letterSpacing: '-0.02em',
  color: '#ffffff',
})

const leadText = style({
  fontFamily: 'var(--f-family)',
  fontSize: 17,
  lineHeight: '22px',
  color: DIM,
})

const supportStage = style(column, fill, { width: '100%', minHeight: 0, alignItems: 'center', justifyContent: 'center', paddingBottom: 24 })

const mugImage = style({ width: 220, maxWidth: '60%', aspectRatio: 660 / 653, objectFit: 'contain' })

const commandRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 12,
  marginTop: 8,
  paddingLeft: 16,
  paddingRight: 12,
  paddingTop: 14,
  paddingBottom: 14,
  borderRadius: 16,
  backgroundColor: '#1c1c1e',
  opacity: { active: 0.7 },
})

const commandCode = style(fill, {
  fontFamily: 'ui-monospace, Menlo, monospace',
  fontSize: 14,
  lineHeight: '20px',
  fontWeight: '500',
  color: '#ffffff',
})

const linkRow = style(row, { alignItems: 'center' })

const connectActions = style(column, { width: '100%', flexShrink: 0, gap: 12, paddingLeft: 24, paddingRight: 24, paddingTop: 28 })

const footerBar = style(column, { width: '100%', paddingLeft: 24, paddingRight: 24, paddingTop: 12, gap: 16 })

const dotsRow = style(row, { alignItems: 'center', justifyContent: 'center', gap: 4 })

const dotHit = style(column, {
  paddingLeft: 4,
  paddingRight: 4,
  paddingTop: 6,
  paddingBottom: 6,
  alignItems: 'center',
  justifyContent: 'center',
})

const dotActive = style({ width: 20, height: 6, borderRadius: 3, backgroundColor: '#ffffff' })

const dotInactive = style({ width: 6, height: 6, borderRadius: 3, backgroundColor: 'rgba(235, 235, 245, 0.3)' })

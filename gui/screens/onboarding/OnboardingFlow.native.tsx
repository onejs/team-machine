import { One, style, systemColor, useRouter, useSafeAreaInsets, type SFSymbolName } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { memo, useCallback, useEffect, useRef, useState } from 'react'
import {
  anyProviderReady,
  completeOnboarding,
  folderLabel,
  folderOptions,
  HOME_FOLDER,
  ONBOARDING_COPY,
  providerSetupState,
  readyProviderIds,
  setupProviders,
} from '~/features/onboarding/onboardingModel'
import { useSelfLocalStatus } from '~/features/onboarding/useSelfLocalStatus'
import { supportPurchasable } from '~/features/tm/support/supportState'
import { column, fill, row, singleLine } from '~/interface/layout'
import { shareContent } from '~/interface/platform/shareContent'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { FolderBrowser } from '~/interface/tm/FolderBrowser'
import { displayFolderPath, useMachineHome } from '~/interface/tm/folderBrowserState'
import { HostedSymbol } from '~/interface/tm/HostedSymbol.native'
import { INSTALL_AND_CONNECT_COMMAND } from '~/interface/tm/installCommand'
import { showMiniToast } from '~/interface/tm/mobile/MiniToast'
import { useProviderSetup } from './useProviderSetup'
import logo from '../../assets/ios.xcassets/TeamMachineLogo.imageset/logo-tm.png?url'
import stack from '../../assets/support/stack.webp?url'
import mug from '../../assets/support/mug.webp?url'

const Swift = iOS

// connect runs before a machine is paired; setup runs on a fresh paired machine
export type OnboardingStage = 'connect' | 'setup'
type Step = 'welcome' | 'connect' | 'support' | 'agents' | 'folder' | 'start'

const STAGE_STEPS: Record<OnboardingStage, readonly Step[]> = {
  connect: supportPurchasable ? ['welcome', 'connect', 'support'] : ['welcome', 'connect'],
  setup: ['agents', 'folder', 'start'],
}

export const OnboardingFlow = memo(function OnboardingFlow({
  stage,
  onScanQr,
  onManualConnect,
  onExploreDemo,
  onStart,
  onReady,
}: {
  stage: OnboardingStage
  onScanQr: () => void
  onManualConnect: () => void
  onExploreDemo: () => void
  // the iPhone new chat, opened in the chosen folder on a signed-in provider
  onStart: (choice: { folder: string; agent?: string }) => void
  onReady?: () => void
}) {
  const insets = useSafeAreaInsets()
  const router = useRouter()
  const steps = STAGE_STEPS[stage]
  const [step, setStep] = useState<Step>(steps[0]!)
  const [copied, setCopied] = useState(false)
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  usePipHidden(true)
  if (!steps.includes(step)) setStep(steps[0]!)

  const { machine, localStatus } = useSelfLocalStatus()
  const providers = setupProviders(localStatus?.providers ?? [])
  const ready = anyProviderReady(providers)
  const agent = readyProviderIds(providers)[0]
  const agentLabel = providers.find((provider) => provider.id === agent)?.label
  const setup = useProviderSetup(stage === 'setup' ? machine : undefined)
  const [folder, setFolder] = useState(HOME_FOLDER)
  const [browsing, setBrowsing] = useState(false)
  const home = useMachineHome(machine?.machine_id)
  const recent = folderOptions(localStatus?.recent_folders ?? [])
  // a folder chosen in the browser joins the list, selected
  const folders = recent.includes(folder) ? recent : [...recent, folder]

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
    if (!steps.includes(next as Step)) return
    if (next !== step) void One.Haptics.selection()
    setStep(next as Step)
  }, [step, steps])

  const advanceStep = useCallback(() => {
    const next = steps[steps.indexOf(step) + 1]
    if (!next) return
    void One.Haptics.selection()
    setStep(next)
  }, [step, steps])

  const copyInstall = useCallback(() => {
    void One.Clipboard.setString(INSTALL_AND_CONNECT_COMMAND)
    void One.Haptics.notification('success')
    setCopied(true)
    showMiniToast('Copied setup command')
    if (copyTimerRef.current) clearTimeout(copyTimerRef.current)
    copyTimerRef.current = setTimeout(() => setCopied(false), 1800)
  }, [])

  const shareCommand = useCallback(() => {
    void One.Haptics.selection()
    void shareContent({ message: INSTALL_AND_CONNECT_COMMAND }).catch((error) => {
      showMiniToast(`Share failed: ${error instanceof Error ? error.message : String(error)}`)
    })
  }, [])

  const stepIndex = steps.indexOf(step)

  return (
    <div
      {...screen}
      data-testid="mobile-onboarding-screen"
      style={{
        paddingBottom: Math.max(insets.bottom, 16) + 12,
        // the duo's status column and a landscape camera side
        paddingLeft: insets.left,
        paddingRight: insets.right,
      }}
    >
      <Swift.Pager
        testID="onboarding-pager"
        selection={step}
        onSelectionChange={selectStep}
        indexDisplayMode="never"
        style={PAGER_STYLE}
      >
        {stage === 'connect' ? [
          <Swift.Page key="welcome" id="welcome" testID="onboarding-page-welcome">
            <div {...page}>
              <div {...heroWrap} style={{ paddingTop: insets.top + 24 }}>
                <img {...heroImage} src={stack} alt="Team Machine on Mac and iPhone" />
                <div {...heroFade} />
              </div>
              <div {...pageCopy}>
                <img {...brandMark} src={logo} alt="" />
                <span {...titleText}>Team Machine</span>
                <span {...leadText}>
                  Run Claude Code, Codex and six other coding agents on your computer. Steer them from your iPhone or iPad.
                </span>
              </div>
            </div>
          </Swift.Page>,

          <Swift.Page key="connect" id="connect" testID="onboarding-page-connect">
            <div {...page} style={{ paddingTop: insets.top + 24 }}>
              <div {...pageCopy}>
                <span {...titleText}>Connect your computer</span>
                <span {...leadText}>Run this command in a terminal on macOS or Linux, then scan the QR code.</span>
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
                    testID="onboarding-share-command"
                    label="Share Command"
                    systemImage="square.and.arrow.up"
                    swiftStyle={LINK_BUTTON}
                    onPress={shareCommand}
                  />
                </div>
              </div>
              <div {...connectActions}>
                <WideButton testID="onboarding-scan-qr" label="Scan QR Code" icon="qrcode.viewfinder" onPress={onScanQr} />
                <WideButton testID="onboarding-manual-connect" label="Enter Address" kind="secondary" onPress={onManualConnect} />
                <WideButton testID="onboarding-explore-demo" label="Explore Demo" kind="tertiary" onPress={onExploreDemo} />
              </div>
            </div>
          </Swift.Page>
        ] : [
          <Swift.Page key="agents" id="agents" testID="onboarding-page-agents">
            <div {...page} style={{ paddingTop: insets.top + 24 }}>
              <div {...pageCopy}>
                <span {...titleText}>{ONBOARDING_COPY.agents.title}</span>
                <span {...leadText}>{ONBOARDING_COPY.agents.lead(machine?.label)}</span>
              </div>
              <div {...group}>
                {providers.map((provider) => {
                  const state = providerSetupState(provider)
                  const busy = setup.busyId === provider.id
                  return (
                    <div key={provider.id} {...groupRow} data-testid={`onboarding-provider-${provider.id}`}>
                      <span {...rowTitle}>{provider.label}</span>
                      {state === 'ready' ? (
                        <div {...readyTag}>
                          <HostedSymbol name="checkmark.circle.fill" size={16} color={systemColor.systemGreen} box={20} />
                          <span {...readyText}>Ready</span>
                        </div>
                      ) : (
                        <Swift.Button
                          testID={`onboarding-provider-${provider.id}-${state}`}
                          label={busy ? setup.busyLabel : state === 'install' ? 'Install' : 'Sign In'}
                          style={TRAILING}
                          swiftStyle={{ ...ROW_BUTTON, disabled: !!setup.busyId && !(busy && setup.cancellable) }}
                          onPress={() => void setup.activate(provider, state)}
                        />
                      )}
                    </div>
                  )
                })}
                {providers.length === 0 ? (
                  <div {...groupRow}>
                    <span {...rowDetail}>{setup.checking ? 'Checking…' : 'Looking for agents on this machine…'}</span>
                  </div>
                ) : null}
              </div>
              {setup.error ? <span {...errorText}>{setup.error}</span> : null}
            </div>
          </Swift.Page>,

          <Swift.Page key="folder" id="folder" testID="onboarding-page-folder">
            <div {...page} style={{ paddingTop: insets.top + 24 }}>
              <div {...pageCopy}>
                <span {...titleText}>{ONBOARDING_COPY.folder.title}</span>
                <span {...leadText}>{ONBOARDING_COPY.folder.lead}</span>
              </div>
              <div {...group} role="radiogroup">
                {folders.map((path) => (
                  <UI.Button
                    key={path}
                    {...groupRow}
                    role="radio"
                    aria-checked={folder === path}
                    data-testid={`onboarding-folder-${folderLabel(path)}`}
                    onClick={() => setFolder(path)}
                  >
                    <HostedSymbol name="folder" size={16} color={DIM} box={22} />
                    <span {...rowTitle}>{folderLabel(path)}</span>
                    {path !== HOME_FOLDER ? <span {...rowDetail}>{displayFolderPath(path, home)}</span> : null}
                    {folder === path ? (
                      <div {...trailing}>
                        <HostedSymbol name="checkmark" size={15} weight="semibold" color={systemColor.systemBlue} box={22} />
                      </div>
                    ) : null}
                  </UI.Button>
                ))}
                <UI.Button {...groupRow} data-testid="onboarding-choose-folder" onClick={() => setBrowsing(true)}>
                  <HostedSymbol name="folder.badge.plus" size={16} color={systemColor.systemBlue} box={22} />
                  <span {...rowTitle} style={{ color: systemColor.systemBlue }}>Choose Folder…</span>
                </UI.Button>
              </div>
            </div>
          </Swift.Page>,

          <Swift.Page key="start" id="start" testID="onboarding-page-start">
            <div {...page} style={{ paddingTop: insets.top + 24 }}>
              <div {...pageCopy}>
                <span {...titleText}>{ONBOARDING_COPY.start.title}</span>
                <span {...leadText}>{ONBOARDING_COPY.start.lead(folderLabel(folder), agentLabel)}</span>
              </div>
            </div>
          </Swift.Page>,
        ]}

        {stage === 'connect' && supportPurchasable ? (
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
          {steps.map((id, index) => (
            <UI.Button
              key={id}
              {...dotHit}
              data-testid={`onboarding-dot-${id}`}
              aria-label={`Step ${index + 1} of ${steps.length}`}
              aria-selected={index === stepIndex}
              onClick={() => selectStep(id)}
            >
              <div {...(index === stepIndex ? dotActive : dotInactive)} />
            </UI.Button>
          ))}
        </div>
        {step === 'welcome' ? (
          <WideButton testID="onboarding-continue" label="Continue" onPress={advanceStep} />
        ) : step === 'support' ? (
          <WideButton testID="onboarding-support" label="Support my work" onPress={() => router.push('/settings/support')} />
        ) : step === 'agents' ? (
          <>
            <WideButton testID="onboarding-continue" label="Continue" disabled={!ready} onPress={advanceStep} />
            {ready ? null : <WideButton testID="onboarding-skip" label="Skip" kind="tertiary" onPress={advanceStep} />}
          </>
        ) : step === 'folder' ? (
          <WideButton testID="onboarding-continue" label="Continue" onPress={advanceStep} />
        ) : step === 'start' ? (
          <>
            <WideButton testID="onboarding-start" label="New Chat" icon="square.and.pencil" onPress={() => onStart({ folder, agent })} />
            <WideButton testID="onboarding-skip" label="Skip" kind="tertiary" onPress={completeOnboarding} />
          </>
        ) : null}
      </div>
      {browsing && machine ? (
        <FolderBrowser
          machineId={machine.machine_id}
          initialPath={folder === HOME_FOLDER ? undefined : folder}
          onChoose={(path) => {
            setFolder(path)
            setBrowsing(false)
          }}
          onCancel={() => setBrowsing(false)}
        />
      ) : null}
    </div>
  )
})

function WideButton({ testID, label, icon, kind = 'primary', disabled, onPress }: {
  testID: string
  label: string
  icon?: SFSymbolName
  kind?: keyof typeof WIDE_BUTTON
  disabled?: boolean
  onPress: () => void
}) {
  return (
    <Swift.Button testID={testID} style={FULL_WIDTH} swiftStyle={{ ...WIDE_BUTTON[kind], disabled }} onPress={onPress}>
      <Swift.HStack spacing={8} swiftStyle={FULL_WIDTH_LABEL}>
        {icon ? <Swift.Image systemName={icon} swiftStyle={BUTTON_ICON} /> : null}
        <Swift.Text text={label} swiftStyle={kind === 'tertiary' ? DEMO_TEXT : BUTTON_TEXT} />
      </Swift.HStack>
    </Swift.Button>
  )
}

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

const WIDE_BUTTON = {
  primary: { ...DARK, buttonStyle: 'borderedProminent', controlSize: 'large', tint: systemColor.systemBlue },
  secondary: { ...DARK, buttonStyle: 'bordered', controlSize: 'large' },
  tertiary: { ...DARK, buttonStyle: 'plain', controlSize: 'large' },
} as const

const ROW_BUTTON = { ...DARK, buttonStyle: 'bordered', controlSize: 'small' } as const
const TRAILING = { marginLeft: 'auto' } as const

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
const page = style(column, fill, { width: '100%', minHeight: 0, overflowY: 'auto', paddingBottom: 44 })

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

// the auto margin sits a short page at the bottom and still lets a tall one scroll to its title.
const pageCopy = style(column, { width: '100%', flexShrink: 0, marginTop: 'auto', paddingLeft: 24, paddingRight: 24, gap: 12 })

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

const group = style(column, { width: '100%', flexShrink: 0, paddingLeft: 24, paddingRight: 24, paddingTop: 24, gap: 8 })

const groupRow = style(row, {
  alignItems: 'center',
  gap: 10,
  minHeight: 48,
  paddingLeft: 16,
  paddingRight: 12,
  borderRadius: 14,
  backgroundColor: '#1c1c1e',
  opacity: { active: 0.7 },
})

const rowTitle = style(singleLine, { fontFamily: 'var(--f-family)', fontSize: 17, fontWeight: '500', color: '#ffffff' })

const rowDetail = style(fill, singleLine, { minWidth: 0, fontFamily: 'var(--f-family)', fontSize: 15, color: DIM })

const trailing = style(row, { alignItems: 'center', marginLeft: 'auto', flexShrink: 0 })

const readyTag = style(trailing, { gap: 4 })

const readyText = style({ fontFamily: 'var(--f-family)', fontSize: 15, fontWeight: '500', color: '#30d158' })

const errorText = style({ fontFamily: 'var(--f-family)', fontSize: 15, color: '#ff453a', paddingLeft: 24, paddingRight: 24, paddingTop: 12 })

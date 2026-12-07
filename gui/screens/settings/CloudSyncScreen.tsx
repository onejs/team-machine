import { One, style, systemColor } from 'one'
import { useEffect, useState, useSyncExternalStore } from 'react'
import { shareContent } from '~/interface/platform/shareContent'
import { Alert } from '~/interface/platform/alert'
import {
  cloudRoutePresentation,
  cloudSyncPresentation,
  useCloudTransportStatus,
} from '~/features/tm/cloud/useCloudTransportStatus'
import {
  currentPendingTrustedDevicePairing,
  subscribePendingTrustedDevicePairing,
} from '~/features/tm/cloud/pendingTrustedDevicePairing'
import { displayTrustedDeviceFingerprint } from '~/features/tm/cloud/trustedDeviceClient'
import { createBrowserBootstrapLinkFromConnectedDevice } from '~/features/tm/browserBootstrapIssuer'
import { useTeamMachineConnection } from '~/features/tm/store'
import { ConnectSheet } from '~/interface/tm/mobile/ConnectSheet'
import { InfoRow, PressRow, Row, Section, settingsCode, settingsMono, settingsNote, settingsProse } from './SettingsScreenRows'
import { MOBILE_CONNECTION_DOT_SIZE } from '~/interface/tm/mobile/mobileVisualTokens'
import { SettingsScreenChrome, isMacSettings } from './SettingsScreenChrome'
import { endpointAuthority } from '~/interface/tm/endpointDisplay'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { column, fill, lines, row, singleLine, textSize } from '~/interface/layout'

const ios = process.env.VXRN_PLATFORM === 'ios'

const statusDot = style(column, { width: MOBILE_CONNECTION_DOT_SIZE, height: MOBILE_CONNECTION_DOT_SIZE, borderRadius: 999 })

const cloudSyncScreen = style(column, fill, { backgroundColor: isMacSettings ? 'transparent' : 'var(--color1)' })

const cloudStatusDetails = style(column, fill, { gap: 'var(--c-space-0-5)' })

const cloudStatusTitle = style(textSize[5], {
  color: 'var(--color12)',
  fontWeight: '600',
  ...(ios && { fontSize: 17, lineHeight: '22px', fontWeight: '400', color: systemColor.label }),
})

const cloudStatusText = style(settingsNote, lines[2])

const cloudRouteDetail = style(settingsNote, singleLine)

const cloudExplanation = style(column, fill, { gap: 'var(--c-space-2-5)' })

const cloudSetupSteps = style(column, { gap: 'var(--c-space-2)' })

const cloudStepRow = style(row, { gap: 'var(--c-space-2)', alignItems: 'flex-start' })

const cloudStepNumber = style(settingsNote, { fontVariant: 'tabular-nums', width: 18 })

const cloudStepDescription = style(settingsProse, fill)

export function CloudSyncScreen() {
  const conformanceScenario = useConformanceScenario()
  const cloud = useCloudTransportStatus()
  const connectionState = useTeamMachineConnection()
  const connection = connectionState.connection
  const [scanOpen, setScanOpen] = useState(false)
  const [browserLinkBusy, setBrowserLinkBusy] = useState(false)
  const [approvalCommandCopied, setApprovalCommandCopied] = useState(false)
  const livePendingPairing = useSyncExternalStore(
    subscribePendingTrustedDevicePairing,
    currentPendingTrustedDevicePairing,
    currentPendingTrustedDevicePairing,
  )
  const conformanceState = conformanceScenario?.drive?.scenarioState
  useEffect(() => {
    if (!conformanceState?.startsWith('settings-e06-')) return
    setScanOpen(conformanceState === 'settings-e06-scan-sheet')
    setBrowserLinkBusy(conformanceState === 'settings-e06-browser-busy-share')
  }, [conformanceState])
  const pendingPairing = conformanceState === 'cloud-b08-approval-needed-section'
    || conformanceState === 'cloud-b08-copy-press-feedback'
    ? {
        version: 1 as const,
        state: 'pending' as const,
        request_id: 'conformance-request-0001',
        network_id: 'conformance-network',
        device_id: 'conformance-phone',
        public_key: 'conformance-public-key',
        key_fingerprint: '0123456789abcdef0123456789abcdef',
        requested_at_ms: conformanceScenario?.nowMs ?? 0,
        expires_at_ms: (conformanceScenario?.nowMs ?? 0) + 300_000,
      }
    : livePendingPairing

  const presentation = cloudSyncPresentation(cloud)
  const on = cloud.mode === 'edge'
    || conformanceState === 'cloud-b08-cloud-on-state'
    || conformanceState === 'settings-e06-route-list'
    || conformanceState === 'settings-e06-browser-busy-share'
  const blocked = cloud.mode === 'blocked'
  const daemonHost = connection.url ? (endpointAuthority(connection.url) ?? connection.url) : null
  const approvalCommand = pendingPairing
    ? `tm app relay device approve ${pendingPairing.request_id}`
    : null

  const shareBrowserLink = async () => {
    if (browserLinkBusy || !on) return
    setBrowserLinkBusy(true)
    try {
      const link = await createBrowserBootstrapLinkFromConnectedDevice()
      await shareContent({ message: link, url: link })
    } catch (error) {
      Alert.alert('Browser link unavailable', error instanceof Error ? error.message : String(error))
    }
    setBrowserLinkBusy(false)
  }

  const deviceLabel = isMacSettings ? 'Mac' : 'phone'
  return (
    <div {...cloudSyncScreen} data-testid="cloud-sync-screen">
      <SettingsScreenChrome detailTitle="Cloud sync">

          <Section title="Status">
            <Row>
              <div {...statusDot} style={{ backgroundColor: `var(--${blocked || on ? presentation.color : 'color7'})` }} />
              <div {...cloudStatusDetails}>
                <span {...cloudStatusTitle}>
                  {on ? 'On' : blocked ? 'Not working' : 'Off'}
                </span>
                <span {...cloudStatusText} data-testid="cloud-sync-status">
                  {on
                    ? `${presentation.label}, ${
                        cloud.syncOrigin
                          ? (endpointAuthority(cloud.syncOrigin) ?? cloud.syncOrigin)
                          : 'no sync origin'
                      }`
                    : blocked
                      ? 'This build needs cloud sync, but no cloud credential is paired.'
                      : daemonHost
                        ? `This ${deviceLabel} talks straight to ${daemonHost}.`
                        : 'No daemon connected.'}
                </span>
              </div>
            </Row>
          </Section>

          {on ? (
            <Section
              title="Browser"
              footer="The link expires after ten minutes and can be used once. It contains no phone bearer or content key."
            >
              <PressRow
                testID="cloud-sync-share-browser-link"
                label={browserLinkBusy ? 'Creating browser link…' : 'Open ControlRoom in a browser'}
                onPress={() => void shareBrowserLink()}
                disabled={browserLinkBusy}
              />
            </Section>
          ) : null}

          {pendingPairing && approvalCommand ? (
            <Section
              title="Approval needed"
              footer="This request stays here while the app keeps pairing in the background."
            >
              <Row>
                <div {...cloudExplanation}>
                  <span {...settingsProse}>
                    The Mac created this request ID after the phone asked to register. Run the
                    complete command below in a normal Terminal on the Mac whose QR you scanned. It
                    approves this phone for your whole Team Machine network.
                  </span>
                  <span {...settingsProse}>
                    Confirm the Terminal and phone fingerprints match before approving.
                  </span>
                  <span {...settingsCode} data-testid="cloud-pairing-approval-command">
                    {approvalCommand}
                  </span>
                  <span {...settingsCode} data-testid="cloud-pairing-fingerprint">
                    {displayTrustedDeviceFingerprint(pendingPairing.key_fingerprint)}
                  </span>
                </div>
              </Row>
              <PressRow
                testID={approvalCommandCopied
                  ? 'cloud-pairing-copy-feedback'
                  : 'cloud-pairing-copy-command'}
                label={approvalCommandCopied ? 'Approval command copied' : 'Copy approval command'}
                onPress={() => {
                  void One.Clipboard.setString(approvalCommand)
                    .then(() => setApprovalCommandCopied(true))
                    .catch((error) => {
                      Alert.alert('Copy failed', error instanceof Error ? error.message : String(error))
                    })
                }}
              />
            </Section>
          ) : null}

          <Section title="What it does">
            <Row>
              <div {...cloudExplanation}>
                <span {...settingsProse}>
                  Pairing from one Mac authorizes this phone for your whole Team Machine network.
                  Cloud sync then keeps the shared session list available without routing it
                  through that Mac.
                </span>
                <span {...settingsProse}>
                  Terminal output, files, and diffs keep coming straight from the Mac that owns
                  them, encrypted end to end. They never pass through the cloud.
                </span>
              </div>
            </Row>
          </Section>

          {on ? (
            <Section title="Machine data">
              {cloud.directRoutes.length > 0 ? (
                cloud.directRoutes.map((route) => {
                  const routePresentation = cloudRoutePresentation(route.kind)
                  return (
                    <Row key={route.machineID}>
                      <div {...statusDot} style={{ backgroundColor: `var(--${routePresentation.color})` }} />
                      <div {...cloudStatusDetails}>
                        <span {...cloudStatusTitle}>
                          {route.machineID}
                        </span>
                        <span
                          {...cloudRouteDetail}
                          data-testid={`cloud-route-${route.machineID}`}
                        >
                          {routePresentation.label},{' '}
                          {endpointAuthority(route.origin) ?? route.origin}
                        </span>
                      </div>
                    </Row>
                  )
                })
              ) : (
                <InfoRow label="Direct routes" value="open on demand" />
              )}
            </Section>
          ) : (
            <Section title="Turn it on">
              <Row>
                <div {...cloudExplanation}>
                  <span {...settingsProse}>
                    Use any Mac in your Team Machine network that already has cloud sync configured.
                    That Mac only confirms the phone. Pairing applies to the whole network.
                  </span>
                  <span {...settingsProse}>
                    The one-time pairing uses Tailscale so the Mac credential stays encrypted all
                    the way to the Mac. You can turn Tailscale off after cloud sync connects.
                  </span>
                  <div {...cloudSetupSteps}>
                    <CloudStep
                      n={1}
                      text="Connect Tailscale on this phone and on the Mac."
                    />
                    <CloudStep
                      n={2}
                      text="Open a normal Terminal on that Mac and run"
                      command="tm cloud pair open"
                    />
                    <CloudStep
                      n={3}
                      text="On the same Mac, run"
                      command="tm app connect"
                    />
                    <CloudStep
                      n={4}
                      text="Scan the QR code here. The phone finishes pairing automatically."
                    />
                  </div>
                  <span {...settingsNote}>
                    The pairing window lasts 15 minutes and closes after this phone connects.
                  </span>
                </div>
              </Row>
              <PressRow
                testID="cloud-scan-qr"
                label="Scan QR code"
                onPress={() => setScanOpen(true)}
              />
            </Section>
          )}
      </SettingsScreenChrome>

      <ConnectSheet
        open={scanOpen}
        onOpenChange={setScanOpen}
        initialMode="scan"
        initialUrl={connection.url}
        initialToken={connection.token}
        initialPin={connection.pin}
        status={connectionState.connection.status}
        error={connection.error}
        conformanceScannerState={conformanceState === 'settings-e06-scan-sheet' ? 'camera' : undefined}
        onConnect={(config) => {
          connectionState.configureConnection(config)
          setScanOpen(false)
        }}
      />
    </div>
  )
}

function CloudStep({ n, text, command }: { n: number; text: string; command?: string }) {
  return (
    <div {...cloudStepRow}>
      <span {...cloudStepNumber}>
        {n}.
      </span>
      <span {...cloudStepDescription}>
        {text}
        {command ? (
          <>
            {' '}
            <span {...settingsMono}>{command}</span>.
          </>
        ) : null}
      </span>
    </div>
  )
}

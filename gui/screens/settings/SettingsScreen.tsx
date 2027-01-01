import { useSessionsReader } from '~/features/session/useSession'
import { openMobileIssueReporter } from '~/interface/tm/mobile/mobileDiagnostics'
import { One, style, systemColor, type SFSymbolName } from 'one'
import { useRouter } from 'one'
import * as UI from 'one/ui'
import { useCallback, useEffect, useState, useSyncExternalStore } from 'react'
import { useLeaveSettings, useOpenSettingsPage } from './settingsPanes'
import {
} from '~/features/tm/spawnModel'
import {
  STT_ENGINE_OPTIONS,
  isOnDeviceSttEngine,
} from '~/interface/tm/sttTypes'
import { isModelSupported } from '~/features/voice/fluidSpeech'
import {
  activeTransport,
  connectionFailureMessage,
  lastConnectionFailure,
  loadConnectionProfile,
  preferredTransport,
  saveConnectionProfile,
  setPreferredTransport,
  transportGap,
  type ConnectionProfile,
  type Transport,
  type TransportPreference,
} from '~/features/tm/connectionProfile'
import { platformDefaultTeamMachineUrl } from '~/features/tm/connectionDefaultUrl'
import {
  cloudSyncPresentation,
  useCloudTransportStatus,
} from '~/features/tm/cloud/useCloudTransportStatus'
import { activatePreferredConnectionProfile } from '~/features/tm/cloud/cloudPairing'
import {
  currentPendingTrustedDevicePairing,
  subscribePendingTrustedDevicePairing,
} from '~/features/tm/cloud/pendingTrustedDevicePairing'
import { deviceKeyStore } from '~/features/tm/encryption/deviceKeyStore'
import { encryptionRandomBytes } from '~/features/tm/encryption/random'
import { resetLocalState } from '~/features/tm/zero/resetLocalState'
import { presentOtaChangelog } from '~/interface/platform/ota-update-notification'
import type { ReleaseNote } from '~/interface/platform/ota-whats-new'
import { OtaWhatsNewSheet } from '~/interface/tm/mobile/OtaWhatsNewSheet'
import { TeamMachineClient } from '~/features/tm/api'
import { isLoopbackDaemonUrl } from '~/features/tm/localDaemonToken'
import { useTeamMachineConnection, useTeamMachineDefaultChat, useTeamMachineSessionsRead } from '~/features/tm/store'
import type { ConnectionStatus } from '~/features/tm/types'
import { ConnectForm } from '~/interface/tm/mobile/ConnectForm'
import { MOBILE_CONNECTION_DOT_SIZE } from '~/interface/tm/mobile/mobileVisualTokens'
import { showFeedback } from '~/interface/platform/toastFeedback'
import {
  PreferenceChoices,
  appVersionLabel,
  compactSettings,
  InfoRow,
  NavRow,
  PrivacyPolicyRow,
  PressRow,
  Row,
  Section,
  SettingsIconBadge,
  SplitRow,
  settingsError,
  settingsRowTitle,
  settingsSuccess,
} from './SettingsScreenRows'
import { OnDeviceModelEditor } from './SettingsScreenSpeech'
import { CheckForUpdatesRow, WHATS_NEW_PREVIEW } from './SettingsScreenUpdates'
import { endpointAuthority, normalizeUrl } from '~/interface/tm/endpointDisplay'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { SEND_LATER_CHOICES, setSendLaterMinutes, useSendLaterMinutes } from '~/interface/tm/mobile/sendLaterPref'
import { FEED_HISTORY_OPTIONS, setFeedHistoryLoad, useFeedHistoryLoad } from '~/interface/tm/mobile/feedHistoryPref'
import { MAIN_SURFACE_OPTIONS, setDefaultMainSurface, useDefaultMainSurface } from '~/features/session/mainSurfacePref'
import { PUT_AWAY_CHOICES, setPutAwayDays, usePutAwayDays } from '~/interface/tm/putAwayPref'
import { setSttEngine, useSttEngine } from '~/interface/tm/sttEnginePref'
import { ATTENTION_PLACEMENT_OPTIONS, setAttentionPlacement, useAttentionPlacement } from '~/interface/tm/attentionPref'
import { ModelsPane } from './ModelsSettings'
import { SettingsPane, SettingsScreenChrome, isMacSettings, settingsGround } from './SettingsScreenChrome'
import { DictationCleanupSection } from './DictationCleanupSection'
import { MachineHealthSection } from './SettingsMachine'
import { MacChatsPreviewCard, MacShortcutsSettingsPane, MacWindowSettingsPane } from './MacSettingsPreviews'
import { NativeChoice } from '~/ui/NativeChoice'
import { reopenOnboarding } from '~/features/onboarding/onboardingModel'
import { column, fill, lines, row, singleLine, textSize } from '~/interface/layout'
import { appSkins, setAppSkinId, useAppSkinId } from '~/interface/skins/skinPref'
import { supportPurchasable, useIsSupporter, usePerksUnlocked } from '~/features/tm/support/supportState'
import { CHROME_FONT_MONO, CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import { setCubeTransitionEnabled, useCubeTransitionEnabled } from '~/interface/tm/mobile/next/viewTransition'
import { ThemeAppearanceControls } from '~/interface/tm/mobile/ThemeAppearanceControls'
import { playHardwareSound } from '~/interface/skins/teAudio'
import { APPEARANCE_OPTIONS, setAppearancePreference, useAppearancePreference } from '~/interface/platform/appearancePref'
import { DENSITY_LABEL, DENSITY_OPTIONS, setDensity, useDensity } from '~/interface/platform/densityPref'

const ios = process.env.VXRN_PLATFORM === 'ios'

const segmentLabel = style(textSize[4], singleLine, { textAlign: 'center' })

const compactSegmentLabel = style(textSize[3], lines[2], { textAlign: 'center' })

const connectionDot = style(column, {
  width: MOBILE_CONNECTION_DOT_SIZE,
  height: MOBILE_CONNECTION_DOT_SIZE,
  borderRadius: 999,
  backgroundColor: 'var(--color7)',
})
const liveConnectionDot = style(connectionDot, { backgroundColor: ios ? systemColor.systemGreen : 'var(--green10)' })
const connectingDot = style(connectionDot, { backgroundColor: ios ? systemColor.systemOrange : 'var(--yellow10)' })
const errorConnectionDot = style(connectionDot, { backgroundColor: ios ? systemColor.systemRed : 'var(--red10)' })
const segmentedTab = style(row, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'transparent', active: 'var(--color4)' },
})
const selectedSegmentedTab = style(segmentedTab, {
  backgroundColor: { default: 'var(--color1)', active: 'var(--color4)' },
})

const settingsScreen = style(column, fill, { backgroundColor: settingsGround })

const connectionDetails = style(column, fill, { gap: 'var(--c-space-0-5)' })

const connectionAddress = style(textSize[3], singleLine, {
  color: 'var(--color10)',
  ...(ios && { fontSize: 15, lineHeight: '20px', color: systemColor.secondaryLabel }),
})

// UISegmentedControl's own height.
const nativeSegmented = style(column, { height: 32 })

// the editor's fields share the rows' leading edge
const connectionEditor = style(column, { padding: compactSettings ? 14 : 'var(--c-space-3-5)' })

const dictationSettings = style(column, fill, { gap: 'var(--c-space-2)' })

const segmentedTabsRow = style(row, {
  minHeight: 44,
  borderRadius: 'var(--c-radius-6)',
  overflow: 'hidden',
  borderColor: 'var(--color6)',
  backgroundColor: 'var(--color3)',
  borderStyle: 'solid',
  borderWidth: 'var(--hairline)',
})

function connectionLabel(status: ConnectionStatus) {
  if (status === 'live') return 'Connected'
  if (status === 'connecting') return 'Connecting…'
  if (status === 'fixture') return 'Demo data'
  if (status === 'disconnected') return 'Disconnected'
  return 'Not connected'
}

const TRANSPORT_LABEL: Record<Transport, string> = {
  direct: 'Direct',
  tunnel: 'Cloudflare tunnel',
  cloud: 'Cloud sync',
}

// Settings's read of the saved ConnectionProfile (multi-endpoint pairing). a
// plain { baseUrl, token } config has no profile — that case falls through to
// the existing single-URL UI.
function useConnectionProfile(activeUrl: string): {
  profile: ConnectionProfile | null
  refresh: () => void
} {
  const [profile, setProfile] = useState<ConnectionProfile | null>(() => loadConnectionProfile())
  const refresh = useCallback(() => setProfile(loadConnectionProfile()), [])
  useEffect(() => {
    // re-pull whenever the active connection changes — covers Save & connect
    // (writes a new profile via the QR-scan path) and Forget all (clears it).
    refresh()
  }, [activeUrl, refresh])
  return { profile, refresh }
}

export type MobileSettingsSubpage = 'connection' | 'appearance' | 'chats' | 'voice' | 'about'

const SUBPAGE_TITLE: Record<MobileSettingsSubpage, string> = {
  connection: 'Connection',
  appearance: 'Appearance',
  chats: 'Chats',
  voice: 'Voice',
  about: 'About',
}

export function SettingsScreen({ subpage }: { subpage?: MobileSettingsSubpage } = {}) {
  const conformanceScenario = useConformanceScenario()
  const readSessions = useSessionsReader()
  const defaultChat = useTeamMachineDefaultChat()
  const sessionsRead = useTeamMachineSessionsRead()
  const connectionState = useTeamMachineConnection()
  const cloudTransport = useCloudTransportStatus()
  const connection = connectionState.connection
  const router = useRouter()
  const openPage = useOpenSettingsPage()
  const leave = useLeaveSettings()
  const feedHistoryLoad = useFeedHistoryLoad()
  const defaultMainSurface = useDefaultMainSurface()
  const attentionPlacement = useAttentionPlacement()
  const putAwayDays = usePutAwayDays()
  const sendLaterMinutes = useSendLaterMinutes()
  const appearance = useAppearancePreference()
  const density = useDensity()
  const [editing, setEditing] = useState(false)
  const [tunnelHostToStart, setTunnelHostToStart] = useState('')
  const [routeError, setRouteError] = useState('')
  const [refreshingConnectionInfo, setRefreshingConnectionInfo] = useState(false)
  const [connectionRefreshNotice, setConnectionRefreshNotice] = useState<{
    readonly kind: 'success' | 'error'
    readonly text: string
  } | null>(null)
  const [confirmClear, setConfirmClear] = useState(false)
  const [clearingLocalState, setClearingLocalState] = useState(false)
  const [clearStateError, setClearStateError] = useState('')
  // __DEV__-only: preview the OTA "What's New" sheet on device (the real path
  // only fires on a published OTA build, never on the Metro/dev bundle).
  const [previewWhatsNew, setPreviewWhatsNew] = useState<readonly ReleaseNote[] | null>(null)
  useEffect(() => {
    const state = conformanceScenario?.drive?.scenarioState
    if (!state?.startsWith('updates-b09-') && state !== 'settings-e11-preview-sheet') return
    setPreviewWhatsNew(
      state === 'updates-b09-one-release-sheet'
        ? WHATS_NEW_PREVIEW.slice(0, 1)
        : WHATS_NEW_PREVIEW,
    )
  }, [conformanceScenario?.drive?.scenarioState])

  const conformanceState = conformanceScenario?.drive?.scenarioState
  useEffect(() => {
    if (!conformanceState?.startsWith('settings-e')) return
    setEditing(
      conformanceState === 'settings-e02-inline-edit-form'
      || conformanceState === 'settings-e02-connecting'
      || conformanceState === 'settings-e02-reconnecting',
    )
    setRefreshingConnectionInfo(conformanceState === 'settings-e03-refreshing')
    setConnectionRefreshNotice(
      conformanceState === 'settings-e03-success-notice'
        ? { kind: 'success', text: 'Connection routes refreshed.' }
        : null,
    )
    setRouteError(
      conformanceState === 'settings-e03-each-route-error'
        ? 'The selected deterministic route is unavailable.'
        : '',
    )
    if (!conformanceState?.startsWith('settings-e07-')) return
    setConfirmClear(conformanceState === 'settings-e07-armed-row')
    setClearingLocalState(conformanceState === 'settings-e07-clearing')
    setClearStateError(
      conformanceState === 'settings-e07-error'
        ? 'Clear failed. Force-quit and reopen the app.'
        : '',
    )
  }, [conformanceState])

  const status = conformanceState === 'settings-e02-connecting'
    || conformanceState === 'settings-e02-reconnecting'
    ? 'connecting'
    : conformanceState === 'settings-e02-disconnected-split'
      || conformanceState === 'settings-e02-unpaired-result'
      ? 'disconnected'
      : connection.status
  const url = conformanceState === 'settings-e02-unpaired-result'
    ? ''
    : conformanceState === 'settings-e02-default-url'
      ? (platformDefaultTeamMachineUrl() || 'http://127.0.0.1:7777')
      : connection.url
  const activeUrl = normalizeUrl(url || '')
  const cloudPresentation = cloudSyncPresentation(cloudTransport)
  const { profile, refresh: refreshProfile } = useConnectionProfile(activeUrl)

  // preferredTransport/activeTransport read module state rather than a store, so
  // they are re-read whenever the live connection moves. the two differ under
  // Automatic, and showing that gap is the point: "set to Automatic" says nothing
  // about which carrier you are actually on, which is how a dead tunnel went on
  // looking healthy.
  const [preference, setPreference] = useState<TransportPreference>(() => preferredTransport())
  const [active, setActive] = useState<Transport | null>(() => activeTransport())
  const pendingApproval = useSyncExternalStore(
    subscribePendingTrustedDevicePairing,
    currentPendingTrustedDevicePairing,
    currentPendingTrustedDevicePairing,
  )
  useEffect(() => {
    setPreference(preferredTransport())
    setActive(activeTransport())
  }, [activeUrl, status, profile, cloudTransport])

  const perksUnlocked = usePerksUnlocked()
  const supporter = useIsSupporter()
  const sttEngine = useSttEngine()
  const [sttEngineOptions, setSttEngineOptions] = useState(() =>
    STT_ENGINE_OPTIONS.filter((item) => !isOnDeviceSttEngine(item.id)),
  )
  useEffect(() => {
    let active = true
    void Promise.all(STT_ENGINE_OPTIONS.map(async ({ id }) =>
      !isOnDeviceSttEngine(id) || await isModelSupported(id).catch(() => false),
    )).then((supported) => {
      if (active) setSttEngineOptions(STT_ENGINE_OPTIONS.filter((_, index) => supported[index]))
    })
    return () => { active = false }
  }, [])

  const refreshConnectionInfo = useCallback(async () => {
    if (refreshingConnectionInfo) return
    setRefreshingConnectionInfo(true)
    setConnectionRefreshNotice(null)
    try {
      await connectionState.refreshConnectionProfile()
      refreshProfile()
      setConnectionRefreshNotice({ kind: 'success', text: 'Connection routes are up to date.' })
    } catch (error) {
      setConnectionRefreshNotice({
        kind: 'error',
        text: error instanceof Error ? error.message : String(error),
      })
    }
    setRefreshingConnectionInfo(false)
  }, [connectionState, refreshProfile, refreshingConnectionInfo])

  // picking a route persists the preference, then re-resolves against it. a chosen
  // route is the ONLY one tried, so when it cannot be reached we say so here
  // instead of quietly connecting over something else.
  const chooseTransport = useCallback(
    async (next: TransportPreference) => {
      setTunnelHostToStart('')
      setRouteError('')
      const updated = setPreferredTransport(next)
      if (!updated) {
        setRouteError('Pair a machine first, then you can choose how to reach it.')
        return
      }
      setPreference(next)
      refreshProfile()
      let preferred
      try {
        preferred = await activatePreferredConnectionProfile({
          profile: updated,
          store: deviceKeyStore,
          randomBytes: encryptionRandomBytes,
        })
      } catch (error) {
        setActive(null)
        setRouteError(error instanceof Error ? error.message : String(error))
        return
      }
      if (!preferred) {
        setActive(null)
        // a refused credential and a dead network are different problems with
        // different fixes. a 429 alone is temporary, while a preceding 401/403
        // means the saved pairing is stale and the user needs to re-pair.
        const failure = lastConnectionFailure()
        setRouteError(connectionFailureMessage(
          failure,
          next === 'auto'
            ? 'No route to this machine right now. Check your network.'
            : `${TRANSPORT_LABEL[next]} did not answer. Check your network.`,
        ))
        return
      }
      if (preferred.transport === 'cloud') {
        refreshProfile()
        setActive('cloud')
        return
      }
      const resolved = preferred.endpoint!
      connectionState.configureConnection({
        baseUrl: resolved.baseUrl,
        token: resolved.token,
        pin: resolved.pin,
      })
    },
    [connectionState, refreshProfile],
  )

  // LAN, Tailscale and the .local name are candidates INSIDE direct, not separate
  // routes, so this row names the address in use rather than listing them. when
  // direct is what's live that's the connected host; otherwise it's the first
  // candidate, as a hint at what picking Direct would try.
  const directHost =
    active === 'direct' && url
      ? (endpointAuthority(url) ?? url)
      : profile?.urls.length
        ? (endpointAuthority(profile.urls[0]) ?? profile.urls[0])
        : null
  const tunnelHost = profile?.tunnelUrl
    ? (endpointAuthority(profile.tunnelUrl) ?? profile.tunnelUrl)
    : null
  const paired = !!profile
  // pairing, routes and saved passwords come from scanning a QR on the phone
  const phone = One.platform === 'ios' || One.platform === 'android'

  // what to say about a route, and it must never be a dead end. the three states
  // are genuinely different problems: never paired at all, paired but this route's
  // credentials were never delivered to this phone, and ready. collapsing the
  // middle one into a greyed `Not available` is what left the owner in a hotel
  // with a Cloudflare row he could not even attempt.
  const routeSubtitle = (transport: Transport): string => {
    const gap = transportGap(profile, transport)
    if (gap === 'unpaired') return 'Needs QR pairing'
    if (transport === 'cloud') {
      if (gap === 'unlearned') return phone ? 'Not set up. Tap to learn how' : 'Not set up. Click to learn how'
      if (gap === 'enrollment') {
        // register the phone before connecting it to the fleet.
        return pendingApproval
          ? 'Waiting for approval on the computer'
          : isMacSettings
            ? 'Approve this Mac on the paired machine'
            : 'Approve this phone on the computer to finish'
      }
      return cloudTransport.mode === 'edge' ? cloudPresentation.label : 'Paired'
    }
    if (transport === 'direct') {
      return gap ? (phone ? 'No address yet. Tap to look again' : 'No address yet. Click to look again') : (directHost ?? '')
    }
    // a tunnel URL without its PIN is the one half-state worth naming exactly:
    // /api/endpoints can deliver the address and never the credential.
    if (!gap) return tunnelHost ?? ''
    return tunnelHost
      ? `${tunnelHost}, no PIN yet. Tap to fetch`
      : 'Not set up yet. Tap to look again'
  }

  // a route this pairing has not learned yet is not a dead end — it is a route
  // the phone can be TOLD about by whichever carrier currently works. so the row
  // runs that relearn instead of pinning a preference for credentials it does not
  // hold, which would strand the phone on a route that can never answer.
  const selectRoute = useCallback(
    async (transport: Transport, startTunnel = false) => {
      setTunnelHostToStart('')
      const gap = transportGap(profile, transport)
      if (!gap) {
        await chooseTransport(transport)
        return
      }
      if (transport === 'cloud') {
        openPage('cloud')
        return
      }
      if (gap === 'unpaired') {
        setRouteError('Scan the code in Settings → Connection → Pair a phone on your computer.')
        return
      }
      setRouteError('')
      if (status !== 'live') {
        setRouteError(
          `Connect on any working route first, then ${TRANSPORT_LABEL[transport]} can be relearned.`,
        )
        return
      }
      if (refreshingConnectionInfo) return
      setConnectionRefreshNotice(null)
      // the same relearn the toolbar button runs, reported HERE instead: a tap on
      // a route row is a question about that route, so its answer belongs beside
      // it rather than as a second notice up in the machine section.
      setRefreshingConnectionInfo(true)
      try {
        if (startTunnel) {
          const { url: baseUrl, token, pin } = connection
          await new TeamMachineClient({ baseUrl, token, pin }).startTunnel()
        }
        await connectionState.refreshConnectionProfile()
      } catch (error) {
        setRefreshingConnectionInfo(false)
        setRouteError(error instanceof Error ? error.message : String(error))
        return
      }
      setRefreshingConnectionInfo(false)
      refreshProfile()
      if (transportGap(loadConnectionProfile(), transport) === null) {
        await chooseTransport(transport)
        return
      }
      if (transport === 'tunnel') setTunnelHostToStart(connection.url)
      setRouteError(
        transport === 'tunnel'
          ? 'This machine has no active Cloudflare tunnel.'
          : 'That machine did not report a local address to use.',
      )
    },
    [
      chooseTransport,
      connection,
      connectionState,
      profile,
      refreshProfile,
      refreshingConnectionInfo,
      openPage,
      status,
    ],
  )

  const editConnection = (
    <PressRow
      testID="settings-edit-connection"
      label="Edit connection"
      onPress={() => setEditing(true)}
    />
  )
  const connectionAction = status === 'disconnected' ? (
    <SplitRow
      left={{
        testID: 'settings-connect',
        label: 'Connect',
        onPress: () =>
          connectionState.configureConnection({ baseUrl: url, token: connection.token }),
      }}
      right={{
        testID: 'settings-remove',
        label: 'Remove',
        danger: true,
        onPress: () => {
          // Remove = forget this daemon; also drop the failover profile so
          // re-resolution can't silently reconnect to the removed endpoint.
          // re-pairing takes a qr scan on the mac, so a stray tap gets undo.
          const removed = { profile: loadConnectionProfile(), baseUrl: url, token: connection.token }
          saveConnectionProfile(null)
          connectionState.configureConnection({ baseUrl: '', token: undefined })
          refreshProfile()
          showFeedback('Connection removed', {
            durationMs: 6000,
            action: {
              label: 'Undo',
              onPress: () => {
                saveConnectionProfile(removed.profile)
                connectionState.configureConnection({ baseUrl: removed.baseUrl, token: removed.token })
                refreshProfile()
              },
            },
          })
        },
      }}
    />
  ) : url ? (
    <PressRow
      testID="settings-disconnect"
      label="Disconnect"
      danger
      onPress={() => connectionState.disconnect()}
    />
  ) : null
  const skinId = useAppSkinId()
  const cubeTransition = useCubeTransitionEnabled()
  const isChrome = skinId === 'chrome'
  const chromeUiTextStyle = isChrome ? { fontFamily: CHROME_FONT_UI } : undefined
  const chromeMonoTextStyle = isChrome ? { fontFamily: CHROME_FONT_MONO, fontSize: 13.5 } : undefined
  const activeSkinTitle = appSkins.find(({ id }) => id === skinId)?.title ?? 'Default'
  const activeSttLabel = sttEngineOptions.find((option) => option.id === sttEngine)?.label
  const routeValue = preference === 'auto' ? 'Automatic' : TRANSPORT_LABEL[preference]
  const nestedMobile = phone && !subpage && !conformanceState?.startsWith('settings-e')

  const statusDot = status === 'live' ? liveConnectionDot : status === 'connecting' ? connectingDot : status === 'error' ? errorConnectionDot : connectionDot
  const machineStatusRow = (
    <Row>
      <div {...statusDot} />
      <div {...connectionDetails}>
        <span {...settingsRowTitle} style={chromeUiTextStyle}>
          {connectionLabel(status)}
        </span>
        <span {...connectionAddress} style={chromeMonoTextStyle}>
          {url ? (endpointAuthority(url) ?? url) : 'No machine paired'}
        </span>
        {/* EC-ERROR-DETAIL: show the failure reason here too (Home already
            shows "· 404"), so Settings isn't a reasonless "not connected". */}
        {status === 'error' && connection.error ? (
          <span {...settingsError}>
            {connection.error}
          </span>
        ) : null}
      </div>
    </Row>
  )

  const connectionSections = (
    <>
      <Section title="Machine">
        {machineStatusRow}
        {!phone && isLoopbackDaemonUrl(connection.url) ? (
          <PressRow label="Pair a phone" onPress={() => openPage('cloud')} />
        ) : null}

        {editing ? (
          <div {...connectionEditor}>
            <ConnectForm
              initialUrl={url}
              initialToken={connection.token}
              initialPin={connection.pin}
              status={status}
              error={connection.error}
              submitLabel="Save & connect"
              compact={compactSettings}
              onConnect={(config) => {
                // a manual "Save & connect" is an explicit single-URL choice —
                // clear any saved failover profile so re-resolution can't switch
                // the user off the host they typed (mirrors ConnectSheet).
                saveConnectionProfile(null)
                connectionState.configureConnection(config)
                setEditing(false)
                refreshProfile()
              }}
            />
          </div>
        ) : editConnection}

        {connectionRefreshNotice ? (
          <Row testID="settings-connection-refresh-notice">
            <span {...(connectionRefreshNotice.kind === 'success' ? settingsSuccess : settingsError)}>
              {connectionRefreshNotice.text}
            </span>
          </Row>
        ) : null}

        {/* EC-BADURL-PERSISTS: one-tap recovery from a bad saved URL — reset to
            the platform default (the local daemon in dev; clears the saved URL
            to the connect flow in prod) without re-scanning a QR. hidden once
            disconnected (the Connect/Remove split owns that state). */}
        {status !== 'disconnected' && url && url !== platformDefaultTeamMachineUrl() ? (
          <PressRow
            testID="settings-reset-default"
            label="Reset to default URL"
            onPress={() =>
              connectionState.configureConnection({
                baseUrl: platformDefaultTeamMachineUrl() || undefined,
                token: connection.token,
              })
            }
          />
        ) : null}

        {/* two-step disconnect: first tap stops the connection instantly (no
            confirm) and clears the session list, keeping the saved daemon. it
            then becomes a Connect | Remove split — reconnect to the remembered
            daemon, or forget it entirely (back to the connect flow). */}
        {connectionAction}
      </Section>

      {paired || phone ? (
        <Section
          title="Route"
          footer={
            paired
              ? 'Automatic uses the first reachable route.'
              : 'Scan a pairing code from your computer to enable all routes.'
          }
        >
          <PreferenceChoices
            label="Route"
            options={[
              {
                testID: 'settings-route-auto',
                title: 'Automatic',
                subtitle: active
                  ? `Using ${TRANSPORT_LABEL[active]}`
                  : status === 'live'
                    ? 'Using the address you entered'
                    : 'Nothing reachable',
                selected: preference === 'auto',
                onPress: () => chooseTransport('auto'),
              },
              ...(['direct', 'tunnel', 'cloud'] satisfies Transport[]).map((transport) => ({
                testID: `settings-route-${transport}`,
                title: TRANSPORT_LABEL[transport],
                subtitle: routeSubtitle(transport),
                selected: preference === transport,
                onPress: () => selectRoute(transport),
              })),
            ]}
          />
          {tunnelHostToStart && tunnelHostToStart === connection.url ? (
            <PressRow label="Start tunnel" onPress={() => void selectRoute('tunnel', true)} />
          ) : null}
          {routeError ? (
            <Row testID="settings-route-error">
              <span {...settingsError}>
                {routeError}
              </span>
            </Row>
          ) : null}
        </Section>
      ) : null}

      <MachineHealthSection />
    </>
  )

  const voiceSections = (
    <Section
      footer={sttEngineOptions.find((o) => o.id === sttEngine)?.description}
    >
      {compactSettings ? (
        <SegmentedTabs
          accessibilityLabel="STT engine tabs"
          options={sttEngineOptions.map((item) => ({ id: item.id, label: item.label }))}
          selectedId={sttEngine}
          testIDPrefix="settings-stt"
          compact
          onSelect={setSttEngine}
        />
      ) : (
        <Row>
          <div {...dictationSettings}>
            <span {...settingsRowTitle} style={chromeUiTextStyle}>
              Dictation
            </span>
            <SegmentedTabs
              accessibilityLabel="STT engine tabs"
              options={sttEngineOptions.map((item) => ({ id: item.id, label: item.label }))}
              selectedId={sttEngine}
              testIDPrefix="settings-stt"
              compact
              onSelect={setSttEngine}
            />
          </div>
        </Row>
      )}
      {isOnDeviceSttEngine(sttEngine) ? <OnDeviceModelEditor engine={sttEngine} /> : null}
      <NavRow
        testID="settings-custom-dictionary"
        title="Custom words"
        onPress={() => openPage('custom-dictionary')}
      />
    </Section>
  )

  const chatsSections = (
    <>
      <MacChatsPreviewCard />
      <Section title={compactSettings ? undefined : 'Open chats in'}>
        <PreferenceChoices label="Open chats in" options={MAIN_SURFACE_OPTIONS.map((option) => ({
          testID: `settings-open-chats-in-${option.id}`,
          title: option.label,
          selected: defaultMainSurface === option.id,
          onPress: () => setDefaultMainSurface(option.id),
        }))} />
      </Section>
      <Section title={compactSettings ? undefined : 'Chats that need you'}>
        <PreferenceChoices label="Chats that need you" options={ATTENTION_PLACEMENT_OPTIONS.map((option) => ({
          testID: `settings-attention-${option.id}`,
          title: option.label,
          selected: attentionPlacement === option.id,
          onPress: () => setAttentionPlacement(option.id),
        }))} />
      </Section>
      <Section
        title={compactSettings ? undefined : 'Put away old chats'}
        footer={compactSettings ? undefined : 'Finished chats nobody has used move to Put away, at the end of the list. They stay open, and come back when something happens in them.'}
      >
        <PreferenceChoices label="Put away old chats" options={PUT_AWAY_CHOICES.map((choice) => ({
          testID: `settings-put-away-${choice}`,
          title: choice ? `After ${choice} days` : 'Never',
          subtitle: compactSettings && choice ? 'Finished chats move to the end of the list' : undefined,
          selected: putAwayDays === choice,
          onPress: () => setPutAwayDays(choice),
        }))} />
      </Section>
      <Section title={compactSettings ? undefined : 'Chat history'}>
        <PreferenceChoices label="Chat history" options={FEED_HISTORY_OPTIONS.map((option) => ({
          testID: `settings-chat-history-${option.id}`,
          title: option.label,
          subtitle: option.subtitle,
          selected: feedHistoryLoad === option.id,
          onPress: () => setFeedHistoryLoad(option.id),
        }))} />
      </Section>

      <Section
        title={compactSettings ? undefined : 'Send later'}
        footer={compactSettings ? undefined : 'Long-press send to hold a message.'}
      >
        <PreferenceChoices label="Send later" options={SEND_LATER_CHOICES.map((choice) => ({
          testID: `settings-send-later-${choice}`,
          title: `${choice} minutes`,
          selected: sendLaterMinutes === choice,
          onPress: () => setSendLaterMinutes(choice),
        }))} />
      </Section>
    </>
  )

  const appearanceSections = (
    <>
      <Section>
        {One.platform === 'ios' ? <PreferenceChoices label="Appearance" options={APPEARANCE_OPTIONS.map((option) => ({
          testID: `settings-appearance-${option}`,
          title: option[0].toUpperCase() + option.slice(1),
          selected: appearance === option,
          onPress: () => setAppearancePreference(option),
        }))} /> : null}
        {One.platform !== 'ios' ? <ThemeAppearanceControls /> : null}
        <PreferenceChoices label="Density" options={DENSITY_OPTIONS.map((option) => ({
          testID: `settings-density-${option}`,
          title: DENSITY_LABEL[option],
          selected: density === option,
          onPress: () => setDensity(option),
        }))} />
        {One.platform === 'ios' ? (
          <Row testID="settings-cube-transition-toggle">
            <div {...connectionDetails}>
              <span {...settingsRowTitle} style={chromeUiTextStyle}>3D cube transition</span>
            </div>
            <UI.Switch.Root
              aria-label="3D cube transition"
              checked={cubeTransition}
              onCheckedChange={setCubeTransitionEnabled}
            >
              <UI.Switch.Thumb />
            </UI.Switch.Root>
          </Row>
        ) : null}
      </Section>

      <Section title={compactSettings ? undefined : 'Skin'}>
        {perksUnlocked ? (
          <PreferenceChoices
            label="Skin"
            options={[
              {
                testID: 'settings-skin-system',
                title: 'Default',
                selected: skinId === 'system',
                onPress: () => setAppSkinId('system'),
              },
              ...appSkins.map(({ id, title }) => ({
                testID: id === 'hardware' ? 'settings-skin-toggle' : `settings-${id}-skin-toggle`,
                title,
                selected: skinId === id,
                onPress: () => {
                  if (id !== 'retro') playHardwareSound('leverFlip')
                  setAppSkinId(id)
                },
              })),
            ]}
          />
        ) : (
          <NavRow
            testID="settings-skins-support"
            title="Skins"
            subtitle="Hardware, Retro Timeline and Y2K, for supporters"
            onPress={() => openPage('support')}
          />
        )}
      </Section>
    </>
  )

  const supportRow = supportPurchasable ? (
    <NavRow
      testID="settings-support"
      leading={paneIcon('heart.fill', '#FF2D55')}
      title={supporter ? 'Supporter' : 'Support my work'}
      subtitle={supporter ? 'Thank you for backing Team Machine' : 'Skins, app icons and priority reports'}
      onPress={() => openPage('support')}
    />
  ) : null

  const tools = (
    <>
      {phone ? (
        <NavRow
          testID="settings-passwords"
          leading={paneIcon('key.fill', '#8E8E93')}
          title="Passwords"
          onPress={() => openPage('passwords')}
        />
      ) : null}
      <NavRow
        testID="settings-telegram"
        leading={paneIcon('paperplane.fill', '#2AABEE')}
        title="Telegram"
        onPress={() => openPage('telegram')}
      />
      <NavRow
        leading={paneIcon('hand.wave.fill', '#34C759')}
        title="Welcome"
        onPress={() => {
          reopenOnboarding()
          leave(ios ? '/' : '/new')
        }}
      />
      <NavRow leading={paneIcon('clock.fill', '#FF9F0A')} title="Automations" onPress={() => openPage('automations')} />
      <NavRow leading={paneIcon('internaldrive.fill', '#8E8E93')} title="Storage" onPress={() => openPage('storage')} />
    </>
  )

  const aboutSections = (
    <>
      <Section>
        {phone ? null : supportRow}
        <PrivacyPolicyRow />
        {/* the id map is only read while assembling a report, so build it on
            press rather than on every session change. */}
        <PressRow
          testID="settings-report-issue"
          label="Report Issue"
          onPress={() =>
            openMobileIssueReporter(
              {
                sessionById: new Map(readSessions().map((session) => [session.id, session])),
                defaultChat,
                sessionsRead,
              },
              connectionState.readDiagnostics(),
              undefined
            )
          }
        />
        <InfoRow
          testID="settings-version-row"
          label="Version"
          value={appVersionLabel()}
        />
        <CheckForUpdatesRow />
        {One.platform === 'ios' ? (
          <PressRow
            testID="settings-changelog"
            label="Changelog"
            onPress={() => void presentOtaChangelog()}
          />
        ) : null}
        <NavRow
          testID="settings-diagnostics"
          title="Diagnostics"
          subtitle="Bundle details"
          onPress={() => openPage('diagnostics')}
        />
        {__DEV__ ? (
          <PressRow
            testID="settings-preview-whats-new"
            label="Preview What's New sheet"
            onPress={() => setPreviewWhatsNew(WHATS_NEW_PREVIEW)}
          />
        ) : null}
      </Section>

      <Section>
        <PressRow
          testID="diagnostics-clear-state"
          danger
          disabled={clearingLocalState}
          label={
            clearingLocalState
              ? 'Clearing local cache…'
              : confirmClear
                ? 'Tap again to clear local cache'
                : 'Clear local cache'
          }
          onPress={async () => {
            if (!confirmClear) {
              setConfirmClear(true)
              setClearStateError('')
              // auto-disarm so the row doesn't sit armed if left untapped
              setTimeout(() => setConfirmClear(false), 4000)
              return
            }
            setConfirmClear(false)
            setClearingLocalState(true)
            setClearStateError('')
            try {
              await resetLocalState()
            } catch (err) {
              console.error('[team-machine] reset local state failed', err)
              setClearStateError('Clear failed. Force-quit and reopen the app.')
            }
            setClearingLocalState(false)
          }}
        />
        {clearStateError ? (
          <Row>
            <span {...settingsError} data-testid="diagnostics-clear-error">
              {clearStateError}
            </span>
          </Row>
        ) : null}
      </Section>
    </>
  )

  if (subpage) {
    return (
      <div {...settingsScreen} style={skinId !== 'system' ? { backgroundColor: 'transparent' } : undefined} data-testid={`settings-${subpage}-screen`}>
        <SettingsScreenChrome
          detailTitle={SUBPAGE_TITLE[subpage]}
          refresh={subpage === 'connection' && paired && status === 'live' ? refreshConnectionInfo : undefined}
          refreshing={refreshingConnectionInfo}
        >
          {subpage === 'connection' ? connectionSections : null}
          {subpage === 'appearance' ? appearanceSections : null}
          {subpage === 'chats' ? chatsSections : null}
          {subpage === 'voice' ? voiceSections : null}
          {subpage === 'voice' ? <DictationCleanupSection /> : null}
          {subpage === 'about' ? aboutSections : null}
        </SettingsScreenChrome>
      </div>
    )
  }

  return (
    <div {...settingsScreen} style={skinId !== 'system' ? { backgroundColor: 'transparent' } : undefined} data-testid="settings-screen">
      <SettingsScreenChrome
        refresh={paired && status === 'live' ? refreshConnectionInfo : undefined}
        refreshing={refreshingConnectionInfo}
      >
        {nestedMobile ? (
          <>
            <Section>
              <NavRow
                testID="settings-nav-connection"
                leading={<div style={{ width: 29, display: 'flex', justifyContent: 'center' }}><div {...statusDot} /></div>}
                title={connectionLabel(status)}
                subtitle={url ? (endpointAuthority(url) ?? url) : 'No machine paired'}
                onPress={() => router.push('/settings/connection' as never)}
              />
            </Section>

            <Section>
              <NavRow
                testID="settings-nav-chats"
                leading={paneIcon('bubble.left.and.bubble.right.fill', '#5E5CE6')}
                title="Chats"
                onPress={() => router.push('/settings/chats' as never)}
              />
              <NavRow
                testID="settings-nav-voice"
                leading={paneIcon('mic.fill', '#FF375F')}
                title="Voice"
                value={activeSttLabel}
                onPress={() => router.push('/settings/voice' as never)}
              />
              <NavRow
                testID="settings-nav-appearance"
                leading={paneIcon('paintbrush.fill', '#0A84FF')}
                title="Appearance"
                value={perksUnlocked ? activeSkinTitle : appearance[0].toUpperCase() + appearance.slice(1)}
                onPress={() => router.push('/settings/appearance' as never)}
              />
            </Section>

            <Section>
              <NavRow testID="settings-nav-models" leading={paneIcon('cpu.fill', '#5856D6')} title="Models" onPress={() => openPage('models')} />
            </Section>

            <Section>{tools}</Section>

            <Section>
              {supportRow}
              <NavRow
                testID="settings-nav-about"
                leading={paneIcon('info.circle', '#8E8E93')}
                title="About"
                onPress={() => router.push('/settings/about' as never)}
              />
            </Section>
          </>
        ) : (
          <>
            <MacWindowSettingsPane />

            <SettingsPane id="connection">
              {connectionSections}
              <Section>{tools}</Section>
            </SettingsPane>

            <SettingsPane id="models">
              <ModelsPane />
            </SettingsPane>

            <SettingsPane id="voice">
              {voiceSections}
              <DictationCleanupSection />
            </SettingsPane>

            <SettingsPane id="chats">
              {chatsSections}
            </SettingsPane>

            <MacShortcutsSettingsPane />

            <SettingsPane id="appearance">
              {appearanceSections}
            </SettingsPane>

            <SettingsPane id="about">
              {aboutSections}
            </SettingsPane>
          </>
        )}
      </SettingsScreenChrome>
      {__DEV__
        || conformanceScenario?.drive?.scenarioState.startsWith('updates-b09-')
        || conformanceScenario?.drive?.scenarioState === 'settings-e11-preview-sheet' ? (
        <OtaWhatsNewSheet notes={previewWhatsNew} onClose={() => setPreviewWhatsNew(null)} />
      ) : null}
    </div>
  )
}

// the permission and dictation pickers were two hand-rolled copies of the same
// segmented control. one implementation, two callers.
function SegmentedTabs<Id extends string>({
  options,
  selectedId,
  onSelect,
  testIDPrefix,
  accessibilityLabel,
  compact,
}: {
  options: { id: Id; label: string }[]
  selectedId: Id
  onSelect: (id: Id) => void
  testIDPrefix: string
  accessibilityLabel: string
  compact?: boolean
}) {
  if (compactSettings) {
    return (
      <PreferenceChoices label="Dictation" options={options.map((item) => ({
        testID: `${testIDPrefix}-${item.id}`,
        title: item.label,
        selected: selectedId === item.id,
        onPress: () => onSelect(item.id),
      }))} />
    )
  }
  if (ios) {
    return (
      <div {...nativeSegmented} aria-label={accessibilityLabel}>
        <NativeChoice
          segmented
          label={accessibilityLabel}
          options={options.map((item) => ({ value: item.id, label: item.label }))}
          selection={selectedId}
          onSelect={(id) => onSelect(id as Id)}
        />
      </div>
    )
  }
  return (
    <div {...segmentedTabsRow} role="group" aria-label={accessibilityLabel}>
      {options.map((item) => {
        const selected = selectedId === item.id
        return (
          <div
            {...(selected ? selectedSegmentedTab : segmentedTab)}
            data-testid={`${testIDPrefix}-${item.id}`}
            key={item.id}
            onClick={() => onSelect(item.id)}
            role="button"
            aria-label={item.label}
            aria-selected={selected}
          >
            <span
              {...(compact ? compactSegmentLabel : segmentLabel)}
              style={{ color: selected ? 'var(--color12)' : 'var(--color10)', fontWeight: '600' }}
            >
              {item.label}
            </span>
          </div>
        )
      })}
    </div>
  )
}

function paneIcon(systemName: SFSymbolName, color: string) {
  return ios ? <SettingsIconBadge systemName={systemName} color={color} /> : undefined
}

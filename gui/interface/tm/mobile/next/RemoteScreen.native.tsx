import { Loader } from '~/interface/Loader'
import { style, systemColor } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { useEffect, useMemo, useRef, useState } from 'react'
import { ScreenShareView, ScreenShareCredentials, type ScreenShareStatus, type ScreenShareViewRef } from 'tm-native'
import { IS_MACOS } from '~/features/tm/platform'
import { TeamMachineClient } from '~/features/tm/api'
import { loadConnectionProfile } from '~/features/tm/connectionProfile'
import { fleetTailnetAddress } from '~/features/tm/fleetEndpoints'
import { useTeamMachineConnectionValue, useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { GlassIconButton } from '../../GlassIconButton'
import { uiState } from '../../uiState'
import { column, cover, row } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import '../../floating-pip.css'

const remoteScreenRow = style(row, { gap: 'var(--c-space-3)', marginTop: 'var(--c-space-3)' })

const Swift = iOS

type Status = ScreenShareStatus

const ScreenShare = ScreenShareCredentials

type PointerMode = 'trackpad' | 'touch'

const pointerModeState = uiState<PointerMode>(
  'screenPointerMode',
  'trackpad',
  (stored): stored is PointerMode => stored === 'trackpad' || stored === 'touch'
)
const usePointerMode = pointerModeState.use

const POINTER_HINT: Record<PointerMode, string> = {
  trackpad: 'Drag anywhere to move the pointer. Tap to click, two-finger tap to right-click, hold then drag to select. Pinch to zoom.',
  touch: 'Tap where you want to click. Hold to right-click, drag to select. Two fingers pan and zoom.',
}

const STATUS_TEXT: Record<Status, string> = {
  authenticating: 'Waiting for authentication',
  locked: 'Authentication failed',
  needsCredential: '',
  connecting: 'Connecting',
  connected: '',
  disconnected: 'Disconnected',
  unreachable: 'Could not reach the Mac',
  refused: 'Screen Sharing is off',
  error: 'Could not connect',
}

// both the direct and the carried connection failed, so neither is about this device's network.
const REACH_ADVICE: Partial<Record<Status, (host: string) => string>> = {
  unreachable: (host) =>
    `${host} did not answer. Check that it is awake and online, then try again.`,
  refused: (host) => `Turn on Screen Sharing on ${host} in System Settings > General > Sharing, then try again.`,
}

// a fleet mac's screen inside a floating card. trackpad mode steers the mac's
// pointer like a laptop trackpad; touch mode clicks under the finger. two fingers
// pan and zoom the picture in both. the first visit to a machine asks for its mac
// account login, which stays on this phone behind face id. the card keeps this
// one view mounted while it is docked, so minimizing keeps the connection.
export function RemoteScreen({ host, onClose }: { host: string; onClose?: () => void }) {
  const viewRef = useRef<ScreenShareViewRef>(null)
  const [status, setStatus] = useState<Status>('authenticating')
  const [message, setMessage] = useState<string>()
  const [attempt, setAttempt] = useState(0)
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [saving, setSaving] = useState(false)
  const pointerMode = usePointerMode()
  const [zoomed, setZoomed] = useState(false)
  const [hint, setHint] = useState(false)
  const connected = status === 'connected'
  const advice = REACH_ADVICE[status]?.(host) ?? message
  const connection = useTeamMachineConnectionValue()
  // the name shown for a mac can differ from its name on the network
  const machine = useTeamMachineMachineRowsSelector((rows) => rows.find((row) => row.label === host)?.machine_id) ?? host
  const address = useMemo(() => fleetTailnetAddress(loadConnectionProfile()?.fleetEndpoints, machine) ?? host, [host, machine])
  const tunnelURL = new TeamMachineClient(
    { baseUrl: connection.url, token: connection.token ?? '', pin: connection.pin ?? '' },
    'daemon'
  ).wsUrl('/ws/screen', { machine })
  // every status, including a failed save, reaches the device log, so a login loop
  // shows which step failed without anyone reproducing it.
  useEffect(() => {
    recordDiagnosticEvent('screen.status', { host, status, message, via: connection.url })
  }, [host, status, message, connection.url])

  // the gestures differ per mode, so each connect and each switch says them once.
  useEffect(() => {
    if (!connected || IS_MACOS) return
    setHint(true)
    const timer = setTimeout(() => setHint(false), 5000)
    return () => clearTimeout(timer)
  }, [connected, pointerMode])

  const retry = () => setAttempt((value) => value + 1)
  const saveLogin = async () => {
    setSaving(true)
    const saved = await ScreenShare.saveCredential(host, username.trim(), password).then(
      () => true,
      (error: Error) => {
        setStatus('error')
        setMessage(`Could not save the login: ${error.message}`)
        return false
      }
    )
    setSaving(false)
    setPassword('')
    if (saved) retry()
  }
  const forgetLogin = async () => {
    await ScreenShare.forgetCredential(host)
    retry()
  }
  const toggleKeyboard = () => {
    viewRef.current?.toggleKeyboard()
  }
  const toggleZoom = () => {
    viewRef.current?.toggleZoom()
  }

  return (
    <div {...remotePage} data-testid="remote-screen">
      <ScreenShareView
        ref={viewRef}
        style={overlayAbsoluteFill}
        host={host}
        address={address}
        tunnelURL={tunnelURL}
        attempt={attempt}
        pointerMode={pointerMode}
        onStatus={(status, message) => {
          setStatus(status)
          setMessage(message ?? undefined)
        }}
        onZoom={setZoomed}
      />

      {connected && hint ? (
        <div {...hintCard} data-testid="remote-screen-hint">
          <span {...hintTitle}>{pointerMode === 'trackpad' ? 'Trackpad' : 'Touch'}</span>
          <span {...hintText}>{POINTER_HINT[pointerMode]}</span>
        </div>
      ) : null}

      {connected && IS_MACOS ? (
        <div {...controls}>
          <div {...secondaryButton} role="button" onClick={toggleZoom} style={{ pointerEvents: 'auto' }}>
            <span {...buttonText}>{zoomed ? 'Fit screen' : 'Zoom in'}</span>
          </div>
        </div>
      ) : connected ? (
        <div {...controls}>
          <div className="tm-pip-pass" style={{ pointerEvents: 'auto' }}>
          <GlassIconButton testID="remote-screen-keyboard" label="Keyboard" size={44} onPress={toggleKeyboard}>
            <Swift.Image systemName="keyboard" style={SYMBOL} swiftStyle={SYMBOL_STYLE} />
          </GlassIconButton>
          <GlassIconButton
            testID="remote-screen-zoom"
            label={zoomed ? 'Fit screen' : 'Zoom in on pointer'}
            size={44}
            onPress={toggleZoom}
          >
            <Swift.Image
              systemName={zoomed ? 'arrow.down.right.and.arrow.up.left' : 'plus.magnifyingglass'}
              style={SYMBOL}
              swiftStyle={SYMBOL_STYLE}
            />
          </GlassIconButton>
          <GlassIconButton
            testID="remote-screen-pointer-mode"
            label={pointerMode === 'trackpad' ? 'Trackpad mode, switch to touch' : 'Touch mode, switch to trackpad'}
            size={44}
            onPress={() => pointerModeState.set(pointerMode === 'trackpad' ? 'touch' : 'trackpad')}
          >
            <Swift.Image
              systemName={pointerMode === 'trackpad' ? 'rectangle.and.hand.point.up.left' : 'hand.tap'}
              style={SYMBOL}
              swiftStyle={SYMBOL_STYLE}
            />
          </GlassIconButton>
          </div>
        </div>
      ) : null}

      {status === 'needsCredential' ? (
        <div {...center}>
          <div {...form} data-testid="remote-screen-login">
            <span {...formTitle}>Sign in to {host}</span>
            <span {...formNote}>
              {IS_MACOS
                ? 'Use the account you log in to the remote Mac with. Team Machine stores it in your Keychain.'
                : 'Use the Mac account you log in with. It stays on this phone, locked by Face ID or Touch ID.'}
            </span>
            <input
              {...loginField}
              className={`${loginField.className} tm-field`}
              data-testid="remote-screen-username"
              aria-label="Account name"
              placeholder="Account name"
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="username"
              value={username}
              onChange={(event) => setUsername(event.currentTarget.value)}
            />
            <input
              {...loginField}
              className={`${loginField.className} tm-field`}
              data-testid="remote-screen-password"
              aria-label="Password"
              placeholder="Password"
              type="password"
              autoComplete="current-password"
              value={password}
              onChange={(event) => setPassword(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') saveLogin()
              }}
            />
            <UI.Button
              {...(saving || !username.trim() || !password ? primaryButtonDisabled : primaryButton)}
              data-testid="remote-screen-save"
              disabled={saving || !username.trim() || !password}
              onClick={saveLogin}
            >
              <span {...buttonText}>Connect</span>
            </UI.Button>
            {onClose ? (
              <UI.Button {...secondaryButton} data-testid="remote-screen-cancel" onClick={onClose}>
                <span {...buttonText}>Cancel</span>
              </UI.Button>
            ) : null}
          </div>
        </div>
      ) : status !== 'connected' ? (
        <div {...center} style={{ pointerEvents: 'none' }}>
          <div className="tm-pip-pass" style={{ pointerEvents: 'auto' }}>
          {status === 'authenticating' || status === 'connecting' ? <Loader color="white" /> : null}
          <span {...statusText}>{STATUS_TEXT[status]}</span>
          {advice ? <span {...messageText}>{advice}</span> : null}
          {status === 'locked' || status === 'error' || status === 'disconnected' || REACH_ADVICE[status] ? (
            <div {...remoteScreenRow}>
              <UI.Button {...primaryButton} onClick={retry}>
                <span {...buttonText}>Try again</span>
              </UI.Button>
              {status === 'error' ? (
                <UI.Button {...secondaryButton} onClick={forgetLogin}>
                  <span {...buttonText}>Change login</span>
                </UI.Button>
              ) : null}
            </div>
          ) : null}
          </div>
        </div>
      ) : null}
    </div>
  )
}

// the swiftui image draws at its glyph size from the leading edge of its host;
// a frame the host's size centers narrow glyphs like xmark in the button.
const SYMBOL_STYLE = {
  imageScale: 'medium',
  fontSize: 18,
  foregroundStyle: systemColor.label,
  frameWithWidthAndHeightAndAlignment: { width: 24, height: 24, alignment: 'center' },
} as const

const remotePage = style(column, { flexGrow: 1, flexShrink: 1, flexBasis: 0, position: 'relative', backgroundColor: 'black' })
const SYMBOL = { width: 24, height: 24 }
// centered between the card's bottom throw corners, which stay free to page.
const controls = style(row, {
  position: 'absolute',
  left: 0,
  right: 0,
  bottom: 20,
  gap: 12,
  justifyContent: 'center',
  pointerEvents: 'none',
})
const hintCard = style(column, {
  position: 'absolute',
  top: 16,
  left: 24,
  right: 24,
  alignItems: 'center',
  gap: 2,
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 16,
  paddingRight: 16,
  borderRadius: 18,
  backgroundColor: 'rgba(0,0,0,0.72)',
  pointerEvents: 'none',
})
const hintTitle = style({ color: 'white', fontSize: 14, fontWeight: '600' })
const hintText = style({ color: 'rgba(255,255,255,0.75)', fontSize: 13, lineHeight: '17px', textAlign: 'center' })
const center = style(column, cover, { alignItems: 'center', justifyContent: 'center', padding: 24 })
const statusText = style({ color: 'white', fontSize: 17, fontWeight: '600', marginTop: 12 })
const messageText = style({ color: 'rgba(255,255,255,0.6)', fontSize: 14, marginTop: 6, textAlign: 'center' })
const form = style(column, {
  boxSizing: 'border-box',
  width: '100%',
  maxWidth: 380,
  gap: 12,
  padding: 20,
  borderRadius: 26,
  backgroundColor: systemColor.secondarySystemBackground,
})
const formTitle = style({ color: systemColor.label, fontSize: 20, fontWeight: '700' })
const formNote = style({ color: systemColor.secondaryLabel, fontSize: 14, lineHeight: '19px' })
const loginField = style({
  boxSizing: 'border-box',
  height: 44,
  borderRadius: 12,
  paddingLeft: 14,
  paddingRight: 14,
  border: 0,
  outlineStyle: 'none',
  fontFamily: 'var(--f-family)',
  fontSize: 16,
  color: systemColor.label,
  backgroundColor: systemColor.tertiarySystemBackground,
})
const button = style(column, {
  height: 44,
  paddingLeft: 20,
  paddingRight: 20,
  borderRadius: 22,
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { default: 1, active: 0.5 },
})
const primaryButton = style(button, { backgroundColor: systemColor.systemBlue })
const primaryButtonDisabled = style(primaryButton, { opacity: 0.5 })
const secondaryButton = style(button, { backgroundColor: 'rgba(255,255,255,0.14)' })
const buttonText = style({ color: 'white', fontSize: 16, fontWeight: '600' })

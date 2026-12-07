import { One, style } from 'one'
import * as UI from 'one/ui'
import { memo, useEffect, useRef, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import type { TeamMachineClientConfig } from '~/features/tm/api'
import type { ConnectionStatus } from '~/features/tm/types'
import {
  connectionFailureMessage,
  loadConnectionProfile,
  resolveConnectionEndpointDetailed,
  saveConnectionProfile,
} from '~/features/tm/connectionProfile'
import { resolveCloudConnectBootstrap } from '~/features/tm/cloud/connectBootstrap'
import { Sheet } from '~/interface/Sheet'
import { ConnectForm } from './ConnectForm'
import { parseConnectPayload } from './connectPayload'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { handleNativeConnectionUrl } from './nativeConnectionLink'
import { pairNativeCloudProfile, pairNativeDirectDevice } from './cloudDevicePairing'
import { QrScanner } from './QrScanner'
import { column, row, textSize } from '~/interface/layout'

const connectSheetColumn = style(column, {
  paddingBottom: 'var(--c-space-2-5)',
})

const connectSheetText = style(textSize[4], { color: 'var(--color10)' })

const connectSheetColumn2 = style(column, {
  marginBottom: 'var(--c-space-2)',
  padding: 'var(--c-space-2-5) var(--c-space-3)',
  borderRadius: 'var(--c-radius-5)',
  backgroundColor: 'var(--red2)',
  borderColor: 'var(--red5)',
  borderStyle: 'solid',
  borderWidth: 'var(--hairline)',
})

const connectSheetText3 = style(textSize[3], {
  userSelect: 'text',
  color: 'var(--red11)',
})

const connectSheetHeaderRow = style(row, {
  paddingBottom: 'var(--c-space-1)',
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 'var(--c-space-3)',
})

const connectSheetHeaderText = style(textSize[7], { fontWeight: '800', color: 'var(--color12)' })

const connectSheetClose = style(textSize[4], { color: 'var(--accent10)', fontWeight: '700' })

export type ConnectSheetMode = 'scan' | 'manual'

// the "+" menu chooses QR vs manual before opening this sheet. this surface only
// hosts the selected scanner/form so the user does not hit a second choice screen.
// a scanned payload with a token connects straight away (picking the reachable url
// among its candidates); a bare URL prefills the manual form for the token.
export const ConnectSheet = memo(function ConnectSheet(props: {
  open: boolean
  onOpenChange: (open: boolean) => void
  initialMode: ConnectSheetMode
  initialUrl?: string
  initialToken?: string
  initialPin?: string
  status: ConnectionStatus
  error?: string
  onConnect: (config: TeamMachineClientConfig) => void
  conformanceScannerState?: 'camera' | 'pairing' | 'invalid' | 'denied'
}) {
  return (
    <Sheet open={props.open} onOpenChange={props.onOpenChange} showHandle={false}>
      <ConnectSheetBody {...props} />
    </Sheet>
  )
}, sameWhileClosed)

const ConnectSheetBody = memo(function ConnectSheetBody({
  open,
  onOpenChange,
  initialMode,
  initialUrl,
  initialToken,
  initialPin,
  status,
  error,
  onConnect,
  conformanceScannerState,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  initialMode: ConnectSheetMode
  initialUrl?: string
  initialToken?: string
  initialPin?: string
  status: ConnectionStatus
  error?: string
  onConnect: (config: TeamMachineClientConfig) => void
  conformanceScannerState?: 'camera' | 'pairing' | 'invalid' | 'denied'
}) {
  const [mode, setMode] = useState<ConnectSheetMode>(initialMode)
  const [prefill, setPrefill] = useState<{ baseUrl?: string; token?: string; pin?: string; scanRevision?: number }>({})
  const [scanConsumed, setScanConsumed] = useState(false)
  const [scanError, setScanError] = useState<string | undefined>(undefined)
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  useEffect(() => {
    if (!open) dismissMobileKeyboard()
  }, [open])

  // reset to the menu-selected mode each time it OPENS, not on close. resetting
  // scanner state on close would synchronously unmount a live QrScanner while its
  // camera session is still running. keeping mode as-is through close lets the
  // scanner stay mounted with active=false during the sheet's exit animation.
  useEffect(() => {
    if (!open) return
    setMode(initialMode)
    setPrefill({})
    setScanConsumed(false)
    setScanError(undefined)
  }, [initialMode, open])

  function onScan(text: string): boolean {
    const payload = parseConnectPayload(text)
    if (!payload) {
      setScanError(
        'Not a Team Machine QR code. Run tm app connect on your Mac and scan again.',
      )
      One.Haptics.impact('soft')
      return false
    }
    setScanError(undefined)
    One.Haptics.impact('soft')
    setScanConsumed(true)
    void handleNativeConnectionUrl(
      text,
      {
        configureConnection: onConnect,
        closeConnect: () => onOpenChange(false),
        dismissKeyboard: dismissMobileKeyboard,
        openManualConnect: (next) => {
          setPrefill((previous) => ({ ...next, scanRevision: (previous.scanRevision ?? 0) + 1 }))
          setMode('manual')
          setScanConsumed(false)
        },
        saveProfile: saveConnectionProfile,
        resolveCloudBootstrap: (scanned, _profile, endpoint) =>
          resolveCloudConnectBootstrap(scanned, endpoint),
        startCloudPairing: async (profile) => {
          saveConnectionProfile(await pairNativeCloudProfile(profile, () => !mountedRef.current))
        },
        startDirectDevicePairing: async (profile, endpoint, pairingNonce) => {
          const paired = await pairNativeDirectDevice(
            profile,
            endpoint,
            () => !mountedRef.current,
            pairingNonce,
          )
          if (paired.deviceID) {
            const current = loadConnectionProfile()
            saveConnectionProfile({ ...(current ?? paired), deviceID: paired.deviceID })
          }
        },
        onCloudPairingError: (message) => Alert.alert('Cloud pairing failed', message),
      },
      resolveConnectionEndpointDetailed,
    )
      .then((result) => {
        if (!mountedRef.current || typeof result === 'string') return
        One.Haptics.impact('soft')
        setScanConsumed(false)
        setScanError(connectionFailureMessage(
          result.failure,
          'Could not reach this Mac. Check that both devices share a network or active tunnel, then scan again.',
        ))
      })
      .catch((err) => {
        One.Haptics.impact('soft')
        setScanConsumed(false)
        setScanError(err instanceof Error ? err.message : String(err))
      })
    return true
  }

  // a manual/single-URL pairing is an explicit "use exactly this host" — clear any
  // saved failover profile so re-resolution can't switch the user off the URL they
  // typed.
  // a device with no camera (the Mac app) pastes the tm app connect link into the URL
  // field instead, and it pairs exactly as scanning its QR would.
  function handleManualConnect(config: { baseUrl: string; token?: string; pin?: string }) {
    if (parseConnectPayload(config.baseUrl, { allowBareUrl: false })) {
      onScan(config.baseUrl)
      return
    }
    saveConnectionProfile(null)
    onConnect(config)
  }

  return mode === 'scan' ? (
        <div {...column} data-testid="connect-scan-sheet">
          <ConnectSheetHeader title="Scan QR Code" onClose={() => onOpenChange(false)} />
          <div {...connectSheetColumn}>
            <span {...connectSheetText}>
              Run tm app connect on your Mac and scan the QR code.
            </span>
          </div>
          {scanError ? (
            <div {...connectSheetColumn2}>
              <span {...connectSheetText3}>
                {scanError}
              </span>
            </div>
          ) : null}
          <QrScanner
            active={open && !scanConsumed}
            conformanceState={conformanceScannerState}
            onResult={onScan}
          />
        </div>
      ) : (
        <div {...column} data-testid="connect-manual-sheet">
          <ConnectSheetHeader title="Enter manually" onClose={() => onOpenChange(false)} />
          <ConnectForm
            key={prefill.scanRevision}
            initialUrl={prefill.baseUrl ?? initialUrl}
            initialToken={prefill.token ?? initialToken}
            initialPin={prefill.pin ?? initialPin}
            status={scanError ? 'error' : status}
            error={scanError ?? error}
            autoFocus={open ? (prefill.baseUrl ? 'pin' : 'url') : undefined}
            onConnect={handleManualConnect}
          />
        </div>
      )
}, sameWhileClosed)

function sameWhileClosed<P extends { open: boolean }>(prev: P, next: P): boolean {
  return !prev.open && !next.open
}

function ConnectSheetHeader({ title, onClose }: { title: string; onClose: () => void }) {
  return (
    <div {...connectSheetHeaderRow}>
      <span {...connectSheetHeaderText}>
        {title}
      </span>
      <UI.Button
        {...connectSheetClose}
        data-testid="connect-sheet-close"
        onClick={onClose}
        nativeButton={false}
        render={<span />}
        aria-label="Cancel connection"
      >
        Cancel
      </UI.Button>
    </div>
  )
}

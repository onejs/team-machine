import { Loader } from '~/interface/Loader'
import { One, style } from 'one'
import * as UI from 'one/ui'
import { useEffect, useRef, useState } from 'react'
import { column, textSize } from '~/interface/layout'

const connectScannerPermissionDenied = style(column, {
  height: 300,
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-4)',
  borderRadius: 'var(--c-radius-7)',
  backgroundColor: 'var(--color2)',
  paddingLeft: 'var(--c-space-6)',
  paddingRight: 'var(--c-space-6)',
})

const qrScannerText = style(textSize[4], { color: 'var(--color10)', textAlign: 'center' })

const connectScanner = style(column, {
  height: 320,
  borderRadius: 'var(--c-radius-7)',
  overflow: 'hidden',
  backgroundColor: '#000000',
})

const connectScannerReticle = style(column, {
  position: 'absolute',
  top: '50%',
  left: '50%',
  width: 200,
  height: 200,
  marginLeft: -100,
  marginTop: -100,
  borderRadius: 'var(--c-radius-8)',
  borderWidth: 2,
  borderColor: 'rgba(255,255,255,0.85)',
  borderStyle: 'solid',
})

const qrScannerColumn = style(column, {
  position: 'absolute',
  inset: 0,
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-2-5)',
  backgroundColor: 'var(--color2)',
})

const qrScannerColumn2 = style(column, {
  height: 300,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 'var(--c-radius-7)',
  backgroundColor: 'var(--color2)',
})

const qrScannerColumn3 = style(column, {
  height: 46,
  paddingLeft: 'var(--c-space-5)',
  paddingRight: 'var(--c-space-5)',
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 'var(--c-radius-6)',
  backgroundColor: 'var(--accent9)',
  opacity: { active: '0.85' },
})

const qrScannerText2 = style(textSize[4], { fontWeight: '700', color: 'var(--accent12)' })

const qrScannerBox = style(column, {
  position: 'absolute',
  top: '50%',
  left: '50%',
  width: 200,
  height: 200,
  marginLeft: -100,
  marginTop: -100,
  borderRadius: 'var(--c-radius-8)',
  borderWidth: 2,
  borderColor: 'rgba(255,255,255,0.85)',
  pointerEvents: 'none',
  borderStyle: 'solid',
})

const qrScannerText3 = style(textSize[3], { color: 'var(--color9)' })

// the QR camera surface for the connect sheet. requests camera permission, then
// shows a live back-camera view. the caller decodes the payload (connectPayload.ts)
// and returns whether it consumed the scan — an unrecognized code re-arms the
// scanner after a beat instead of going dead on the first bad frame.
export function QrScanner({
  active = true,
  conformanceState,
  onResult,
}: {
  active?: boolean
  conformanceState?: 'camera' | 'pairing' | 'invalid' | 'denied'
  onResult: (text: string) => boolean
}) {
  const [permission, setPermission] = useState<{ granted: boolean }>()
  const firedRef = useRef(false)
  const rearmTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  useEffect(() => {
    let mounted = true
    void One.ImagePicker.getCameraPermissions().then((result) => {
      if (mounted) setPermission(result)
    })
    return () => { mounted = false }
  }, [])

  const requestPermission = () => {
    void One.ImagePicker.requestCameraPermissions().then(setPermission)
  }

  useEffect(() => {
    if (!active) {
      firedRef.current = true
      if (rearmTimerRef.current) clearTimeout(rearmTimerRef.current)
      rearmTimerRef.current = undefined
    } else {
      firedRef.current = false
    }
  }, [active])

  useEffect(() => {
    return () => {
      if (rearmTimerRef.current) clearTimeout(rearmTimerRef.current)
    }
  }, [])

  if (conformanceState === 'denied') {
    return (
      <div {...connectScannerPermissionDenied} data-testid="connect-scanner-permission-denied">
        <span {...qrScannerText}>
          Allow camera access to scan the QR from tm app connect.
        </span>
      </div>
    )
  }

  if (conformanceState) {
    return (
      <div {...connectScanner} data-testid="connect-scanner">
        {conformanceState === 'camera' ? (
          <div {...connectScannerReticle} data-testid="connect-scanner-reticle" />
        ) : (
          <div
            {...qrScannerColumn}
            data-testid={conformanceState === 'pairing' ? 'connect-scanner-pairing' : 'connect-scanner-invalid'}
          >
            {conformanceState === 'pairing' ? <Loader /> : null}
            <span
              {...textSize[3]}
              style={{ color: conformanceState === 'invalid' ? 'var(--red10)' : 'var(--color9)' }}
            >
              {conformanceState === 'invalid'
                ? 'That QR is not a Team Machine connection code.'
                : 'checking connection…'}
            </span>
          </div>
        )}
      </div>
    )
  }

  if (!permission) {
    return (
      <div {...qrScannerColumn2}>
        <Loader />
      </div>
    )
  }

  if (!permission.granted) {
    return (
      <div {...connectScannerPermissionDenied}>
        <span {...qrScannerText}>
          Allow camera access to scan the QR from tm app connect.
        </span>
        <UI.Button
          {...qrScannerColumn3}
          onClick={requestPermission}
          aria-label="Allow camera"
        >
          <span {...qrScannerText2}>
            Allow camera
          </span>
        </UI.Button>
      </div>
    )
  }

  return (
    <div {...connectScanner}>
      <UI.Camera
        style={{ flex: 1 }}
        active={active}
        facing="back"
        codeTypes={['qr']}
        onCodeScanned={({ data }) => {
          if (!active || firedRef.current) return
          firedRef.current = true
          if (!onResult(data)) {
            rearmTimerRef.current = setTimeout(() => {
              firedRef.current = false
              rearmTimerRef.current = undefined
            }, 1200)
          }
        }}
      />
      {active ? (
        // a simple reticle to aim with
        <div {...qrScannerBox} />
      ) : (
        // camera stopped (scan consumed / sheet hidden): cover the frozen frame.
        <div {...qrScannerColumn}>
          <Loader />
          <span {...qrScannerText3}>
            checking connection…
          </span>
        </div>
      )}
    </div>
  )
}

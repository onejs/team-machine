import { Loader } from '~/interface/Loader'
import { memo, useCallback, useState } from 'react'
import { triggerOtaCheck } from '~/interface/platform/ota-update-notification'
import { otaOutcomeMessage } from '~/interface/platform/ota-update-orchestrator'
import type { ReleaseNote } from '~/interface/platform/ota-whats-new'
import { style, systemColor } from 'one'
import * as UI from 'one/ui'
import { IS_MACOS } from '~/features/tm/platform'
import { column, fill, lines, row, singleLine, textSize } from '~/interface/layout'

const updateCopy = style(column, fill, { gap: 'var(--c-space-0-5)' })

const ios = process.env.VXRN_PLATFORM === 'ios'

// an action row like the other settings actions: regular weight, no chevron.
const updateLabel = style(textSize[5], singleLine, {
  color: IS_MACOS ? systemColor.systemBlue : 'var(--accent10)',
  ...(IS_MACOS && { fontSize: 13, lineHeight: '17px', fontWeight: '500' }),
  ...(ios && { fontSize: 17, lineHeight: '22px' }),
})

const updateStatus = style(textSize[2], lines[2], {
  color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color10)',
  ...(IS_MACOS && { fontSize: 12, lineHeight: '16px' }),
  ...(ios && { fontSize: 15, lineHeight: '20px', color: systemColor.secondaryLabel }),
})

const updateRowDisabled = style(row, {
  alignItems: 'center',
  gap: IS_MACOS ? 10 : 'var(--c-space-3)',
  padding: IS_MACOS ? '8px 14px' : 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: IS_MACOS ? 40 : 52,
})
const updateRow = style(updateRowDisabled, {
  backgroundColor: IS_MACOS
    ? {
        default: 'transparent',
        hover: 'light-dark(rgba(0, 0, 0, 0.035), rgba(255, 255, 255, 0.05))',
        active: 'light-dark(rgba(0, 0, 0, 0.065), rgba(255, 255, 255, 0.09))',
      }
    : { active: 'var(--color3)' },
})

// __DEV__-only sample for previewing the What's New sheet on device - two releases
// (so the grouped/skipped-release layout is exercised), realistic commit subjects.
export const WHATS_NEW_PREVIEW: readonly ReleaseNote[] = [
  {
    gitCommit: '43af4d71f0aa11223344',
    previousGitCommit: '305fa069aabbccddeeff',
    runtimeVersion: '49',
    appVersion: '1.0.0',
    publishedAt: '2026-06-27T17:00:00.000Z',
    commits: [
      { sha: '43af4d7', subject: 'Stop stale tool-call spinners that never resolve.' },
      { sha: '0f73067', subject: 'Keep terminal pip controls above home indicator.' },
      { sha: 'a3cbd24', subject: 'Shrink settled overview ticker tracks.' },
    ],
  },
  {
    gitCommit: '305fa069aabbccddeeff',
    previousGitCommit: '11aabb2233445566778899',
    runtimeVersion: '49',
    appVersion: '1.0.0',
    publishedAt: '2026-06-26T12:30:00.000Z',
    commits: [
      { sha: '305fa06', subject: 'Decouple session first paint.' },
      { sha: '6d52cb5', subject: 'Tag dictated voice messages.' },
    ],
  },
]

// "Check for updates" action row: drives the shared OTA flow on demand and shows
// the outcome inline. While checking it shows a spinner; after,
// it shows a one-line status ("up to date", "downloaded - relaunch", etc.). A
// successful accept reloads the bundle, so this view is gone before any text sets.
export const CheckForUpdatesRow = memo(function CheckForUpdatesRow() {
  const [busy, setBusy] = useState(false)
  const [statusText, setStatusText] = useState('')

  const onCheck = useCallback(async () => {
    if (busy) return
    setBusy(true)
    setStatusText('')
    try {
      setStatusText(otaOutcomeMessage(await triggerOtaCheck({ manual: true })))
    } catch {
      setStatusText(otaOutcomeMessage('error'))
    }
    setBusy(false)
  }, [busy])

  const handlePress = useCallback(() => {
    void onCheck()
  }, [onCheck])

  return (
    <UI.Button
      {...(busy ? updateRowDisabled : updateRow)}
      data-testid="settings-check-updates"
      disabled={busy}
      onClick={busy ? undefined : handlePress}
      aria-label="Check for updates"
      aria-disabled={busy}
      aria-busy={busy}
    >
      <div {...updateCopy}>
        <span {...updateLabel}>
          {busy ? 'Checking for updates…' : 'Check for updates'}
        </span>
        {statusText ? (
          <span {...updateStatus}>
            {statusText}
          </span>
        ) : null}
      </div>
      {busy ? <Loader /> : null}
    </UI.Button>
  )
})

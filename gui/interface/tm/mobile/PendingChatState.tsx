import { PlaceholderLines } from '~/interface/Loader'
import { IS_MACOS, IS_WEB } from '~/features/tm/platform'
import { useEffect, useLayoutEffect, useMemo, useState, type ReactNode } from 'react'
import { closeFailedPendingSessionLaunch, retryPendingSessionLaunch, type PendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { LaunchSignIn } from '../LaunchSignIn'
import { useTeamMachineCommands } from '~/features/tm/store'
import { createPendingWorktreeLaunch } from '~/features/tm/useTeamMachineActions'
import { style, systemColor, useRouter, type Value } from 'one'
import * as UI from 'one/ui'
import { Values, useValue } from 'one/values'
import { column, fill, lines, row, scrollY, textSize } from '~/interface/layout'
import { getComposerDraft, stashComposerDraft } from '../composerDrafts'
import { CHOOSE_CHAT_FOLDER_HREF, NEW_CHAT_DRAFT } from '../workspace/chats/chatUrl'

const centeredChatStage = style(column, fill, {
  overflow: 'hidden',
})

const pendingChatContent = style(column, fill, {
  alignItems: 'center', justifyContent: 'center', paddingLeft: 'var(--c-space-6)',
  paddingRight: 'var(--c-space-6)', gap: 'var(--c-space-3)',
})

const ios = process.env.VXRN_PLATFORM === 'ios'

const pendingChatStateText = style(textSize[4], {
  color: 'var(--color11)',
  fontWeight: '600',
  textAlign: 'center',
  ...(ios && { fontSize: 17, lineHeight: '22px', color: systemColor.label }),
})

const pendingChatDetail = style(textSize[3], lines[4], {
  color: 'var(--color9)',
  textAlign: 'center',
  ...(ios && { fontSize: 15, lineHeight: '20px', color: systemColor.secondaryLabel }),
})

const pendingActions = style(row, { gap: 'var(--c-space-3)' })
const checkoutCard = style(column, { gap: 8, width: '100%', maxWidth: 480, minHeight: 0, alignItems: 'flex-start' })
const checkoutHeading = style(textSize[4], { color: 'var(--color12)', fontWeight: '600' })
const checkoutDetail = style(textSize[3], { color: 'var(--color10)', overflowWrap: 'anywhere' })
const checkoutLog = style(scrollY, textSize[2], {
  maxHeight: 220, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', color: 'var(--color11)',
})

const pendingRetry = style(column, {
  minHeight: 44,
  justifyContent: 'center',
  paddingInline: 'var(--c-space-3)',
  opacity: { default: 1, active: 0.55 },
})

const pendingRetryLabel = style(textSize[3], {
  color: 'var(--accent10)',
  fontWeight: '600',
  ...(ios && { fontSize: 17, lineHeight: '22px', color: systemColor.systemBlue }),
})

const PENDING_CHAT_LINES = ['38%', '82%', '62%'] as const

const SLOW_START_MS = 20_000

export function CenteredChatStage({
  topInset = 0,
  bottomInset = 0,
  bottomReserve,
  ground,
  testId,
  children,
}: {
  topInset?: number
  bottomInset?: number
  bottomReserve?: Value<number>
  ground?: string
  testId?: string
  children: ReactNode
}) {
  const restingBottom = useValue(bottomInset)
  useLayoutEffect(() => {
    restingBottom.set(bottomInset)
  }, [bottomInset, restingBottom])
  const motion = useMemo(() => {
    if (!bottomReserve) return undefined
    const { min, multiply, subtract } = Values
    return {
      y: multiply(min(0, subtract(restingBottom, bottomReserve)), 0.5),
    }
  }, [bottomReserve, restingBottom])
  return (
    <div {...centeredChatStage} data-testid={testId} style={ground ? { backgroundColor: ground } : undefined}>
      <div
        {...pendingChatContent}
        style={{ paddingTop: topInset, paddingBottom: bottomInset }}
        motion={motion}
      >
        {children}
      </div>
    </div>
  )
}

export function PendingChatState({ launch, topInset = 0, bottomInset = 0, bottomReserve, ground }: {
  launch: PendingSessionLaunch
  topInset?: number
  bottomInset?: number
  bottomReserve?: Value<number>
  ground?: string
}) {
  // a launch that neither fails nor finishes is a stuck machine or sign-in, not progress.
  const [slow, setSlow] = useState(false)
  useEffect(() => {
    setSlow(false)
    if (launch.error) return
    const timer = setTimeout(() => setSlow(true), SLOW_START_MS)
    return () => clearTimeout(timer)
  }, [launch.error, launch.sessionId, launch.placeholderId])
  return (
    <CenteredChatStage
      topInset={topInset}
      bottomInset={bottomInset}
      bottomReserve={bottomReserve}
      ground={ground}
      testId="pending-chat-state"
    >
      {launch.checkout ? <CheckoutLaunchState launch={launch} checkout={launch.checkout} /> : launch.error ? (
        <>
          <span {...pendingChatStateText}>Chat could not start</span>
          <span {...pendingChatDetail}>{launch.error}</span>
          <div {...pendingActions}>
            <LaunchSignIn error={launch.error} account={launch.session.launch_account} />
            <UI.Button {...pendingRetry} onClick={() => retryPendingSessionLaunch(launch.placeholderId)}>
              <span {...pendingRetryLabel}>Retry</span>
            </UI.Button>
            <UI.Button {...pendingRetry} onClick={() => closeFailedPendingSessionLaunch(launch.placeholderId)}>
              <span {...pendingRetryLabel}>Close</span>
            </UI.Button>
          </div>
        </>
      ) : (
        <>
          <PlaceholderLines
            widths={PENDING_CHAT_LINES}
            height={12}
            gap={10}
            surfaceHeight={72}
            style={{ maxWidth: 320 }}
          />
          {IS_WEB || IS_MACOS ? <span {...pendingChatStateText} role="status">Starting chat…</span> : null}
          {slow ? (
            <span {...pendingChatDetail}>
              This is taking longer than usual. The machine may be offline or its agent signed out.
            </span>
          ) : null}
        </>
      )}
    </CenteredChatStage>
  )
}

function CheckoutLaunchState({ launch, checkout }: { launch: PendingSessionLaunch; checkout: NonNullable<PendingSessionLaunch['checkout']> }) {
  const router = useRouter()
  const commands = useTeamMachineCommands()
  const [showLog, setShowLog] = useState(false)
  const detail = launch.error?.split('\n', 1)[0]
  const missing = !!detail && (/checkout is missing/i.test(detail) || (checkout.stage !== 'setup'
    && /no worktree |no such file or directory|directory .*(?:does not exist|not found)|not a directory/i.test(detail)))
  const heading = launch.error
    ? missing ? 'Checkout is missing' : checkout.stage === 'setup' ? 'Worktree setup failed' : 'Chat could not start'
    : checkout.stage === 'creating' ? 'Creating worktree…'
    : checkout.stage === 'setup' ? 'Running worktree setup…' : 'Starting chat…'
  const chooseFolder = async () => {
    const draft = getComposerDraft(launch.placeholderId)
    const existing = getComposerDraft(NEW_CHAT_DRAFT)
    stashComposerDraft(NEW_CHAT_DRAFT, {
      ...existing,
      draft: [checkout.prompt, draft.draft, existing.draft].filter((part) => part.trim()).join('\n\n'),
      attachments: [...draft.attachments, ...existing.attachments],
    })
    await closeFailedPendingSessionLaunch(launch.placeholderId)
    router.replace(CHOOSE_CHAT_FOLDER_HREF, { scroll: false })
  }
  const retry = () => {
    const plan = checkout.plan
    const id = launch.session.worktree_id
    const path = launch.session.cwd
    const run = plan && createPendingWorktreeLaunch({
      commands,
      ...plan,
      created: plan.createTree && id && path ? { id, path } : undefined,
      prepared: checkout.stage === 'starting',
    })
    retryPendingSessionLaunch(launch.placeholderId, run && ((requestId, progress) => run(progress, requestId)))
  }
  const base = checkout.base?.replace(/^refs\/(heads|remotes)\//, '')
  return (
    <div {...checkoutCard} data-testid="checkout-launch-state">
      <span {...checkoutHeading} role="status">{heading}</span>
      <span {...checkoutDetail}>{checkout.machine ?? launch.session.machine_id}</span>
      {launch.session.cwd ? <span {...checkoutDetail}>{launch.session.cwd}</span> : null}
      {checkout.branch ? <span {...checkoutDetail}>{base ? `${checkout.branch} from ${base}` : checkout.branch}</span> : null}
      {launch.error ? <>
        <span {...checkoutDetail}>{detail}</span>
        <div {...pendingActions}>
          <LaunchSignIn error={launch.error} account={launch.session.launch_account} />
          <UI.Button {...pendingRetry} onClick={retry}>
            <span {...pendingRetryLabel}>{missing ? 'Check again' : 'Retry'}</span>
          </UI.Button>
          {missing ? (
            <UI.Button {...pendingRetry} onClick={() => void chooseFolder()}>
              <span {...pendingRetryLabel}>Choose folder</span>
            </UI.Button>
          ) : null}
          {launch.error.includes('\n') ? (
            <UI.Button {...pendingRetry} onClick={() => setShowLog(!showLog)}>
              <span {...pendingRetryLabel}>{showLog ? 'Hide log' : 'View log'}</span>
            </UI.Button>
          ) : null}
          {!missing ? (
            <UI.Button {...pendingRetry} onClick={() => void closeFailedPendingSessionLaunch(launch.placeholderId)}>
              <span {...pendingRetryLabel}>Close</span>
            </UI.Button>
          ) : null}
        </div>
        {showLog ? <div {...checkoutLog}>{launch.error}</div> : null}
      </> : null}
    </div>
  )
}

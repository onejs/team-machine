import { style, useRouter } from 'one'
import * as UI from 'one/ui'
import { useState } from 'react'
import { TeamMachineClient } from '~/features/tm/api'
import type { ProviderSetupRow } from '~/features/tm/fleetPolicy'
import { startPendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { placeholderSessionRow } from '~/features/tm/sessionView'
import {
  useTeamMachineCommands,
  useTeamMachineConnectionValue,
  useTeamMachineMachineRowsSelector,
} from '~/features/tm/store'
import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import { useMachineConfigCatalogRow } from '~/features/workspace/useWorkspace'
import { Check, Folder, RefreshCw, Terminal } from '~/interface/icons/lucide'
import { column, row, singleLine, textSize } from '~/interface/layout'
import { copyText } from '~/interface/platform/siteActions'
import { setMainSurfacePref } from '~/features/session/mainSurfacePref'
import { CONVERSATION_GUTTER } from '../../style'
import { chatHref } from './chatUrl'

const selectSelfMachine = (rows: readonly MachineRow[]) => rows.find((item) => item.role === 'self')

export function useSelfLocalStatus() {
  const machine = useTeamMachineMachineRowsSelector(selectSelfMachine)
  const { row: catalog } = useMachineConfigCatalogRow(machine?.machine_id, undefined)
  return {
    machine,
    localStatus: catalog?.fleet_configuration?.local_status,
  }
}

export function folderBasename(path: string): string {
  const trimmed = path.replace(/\/+$/, '')
  if (!trimmed || trimmed === '~') return 'No project'
  const idx = trimmed.lastIndexOf('/')
  return idx >= 0 ? trimmed.slice(idx + 1) || trimmed : trimmed
}

export function WelcomeSection({
  selectedFolder,
  onSelectFolder,
  onAddFolder,
}: {
  selectedFolder: string | undefined
  onSelectFolder: (path: string) => void
  onAddFolder: () => void
}) {
  const router = useRouter()
  const connection = useTeamMachineConnectionValue()
  const commands = useTeamMachineCommands()
  const { machine, localStatus } = useSelfLocalStatus()
  const [checking, setChecking] = useState(false)
  const [copiedId, setCopiedId] = useState<string | null>(null)
  const [signingInId, setSigningInId] = useState<string | null>(null)
  const [error, setError] = useState('')

  const providers = localStatus?.providers ?? []
  const visibleProviders = providers.filter((item) => item.installed || item.install_command)
  const recentFolders = localStatus?.recent_folders ?? []

  async function recheck() {
    if (connection.status !== 'live') return
    setChecking(true)
    setError('')
    try {
      const client = new TeamMachineClient({
        baseUrl: connection.url,
        token: connection.token,
        pin: connection.pin,
      })
      await client.refreshLocalHealth()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not refresh status')
    } finally {
      setChecking(false)
    }
  }

  async function signIn(provider: ProviderSetupRow) {
    if (connection.status !== 'live' || !machine) {
      await copyCommand(provider.id, provider.sign_in_command)
      return
    }
    setSigningInId(provider.id)
    setError('')
    try {
      const placeholder: SessionRow = {
        ...placeholderSessionRow('', `Sign in to ${provider.label}`),
        machine_id: machine.machine_id,
        command: [provider.sign_in_command],
        cwd: '~',
        scope: 'sign-in',
        harness: 'shell',
        runner: 'shell',
        runner_mode: 'terminal',
        slug: `sign-in-${provider.id}`,
      }
      const placeholderId = await startPendingSessionLaunch(placeholder, async (requestId) => {
        const sessionId = await commands.spawnSiblingSession(
          placeholder,
          {
            runner: 'shell',
            cwd: '~',
            requestId,
          },
          '',
        )
        setMainSurfacePref(sessionId, 'terminal')
        await commands.sendTerminalInput(sessionId, `${provider.sign_in_command}\r`)
        return sessionId
      })
      setMainSurfacePref(placeholderId, 'terminal')
      void router.replace(chatHref(placeholderId), { scroll: false })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not open sign-in terminal')
    } finally {
      setSigningInId(null)
    }
  }

  async function copyCommand(id: string, command: string) {
    await copyText(command)
    setCopiedId(id)
    setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 2000)
  }

  return (
    <div {...container} data-testid="welcome-section">
      <div {...headerRow}>
        <span {...machineTitle}>{machine?.label || 'This machine'}</span>
        <UI.Button {...ghostButton} disabled={checking || connection.status !== 'live'} onClick={() => void recheck()}>
          <RefreshCw size={13} color="color10" />
          <span {...ghostButtonText}>{checking ? 'Checking…' : 'Recheck'}</span>
        </UI.Button>
      </div>

      {visibleProviders.length ? (
        <div {...providerList}>
          {visibleProviders.map((provider, index) => {
            const ready = provider.installed && provider.signed_in === true
            const signedOut = provider.installed && provider.signed_in !== true
            const statusLabel = ready
              ? undefined
              : signedOut
                ? provider.signed_in === false ? 'Signed out' : 'Sign in to check'
                : 'Not installed'
            return (
              <div key={provider.id} {...providerRow} style={index > 0 ? rowDivider : undefined}>
                <div {...providerInfo}>
                  <span {...providerName}>{provider.label}</span>
                  {statusLabel ? <span {...providerStatus}>{statusLabel}</span> : null}
                </div>
                {ready ? (
                  <span {...readyTag}>
                    <Check size={13} color="var(--green11)" />
                    <span {...readyText}>Ready</span>
                  </span>
                ) : signedOut ? (
                  <UI.Button
                    {...actionButton}
                    disabled={signingInId === provider.id}
                    onClick={() => void signIn(provider)}
                  >
                    <Terminal size={13} color="color12" />
                    <span {...actionButtonText}>
                      {signingInId === provider.id ? 'Opening…' : 'Sign in'}
                    </span>
                  </UI.Button>
                ) : provider.install_command ? (
                  <UI.Button
                    {...actionButton}
                    onClick={() => void copyCommand(provider.id, provider.install_command!)}
                  >
                    <span {...actionButtonText}>
                      {copiedId === provider.id ? 'Copied' : 'Install'}
                    </span>
                  </UI.Button>
                ) : null}
              </div>
            )
          })}
        </div>
      ) : null}

      <div {...folderSection}>
        <span {...sectionLabel}>Start in a folder</span>
        <div {...folderRow}>
          {recentFolders.map((path) => {
            const active = selectedFolder === path
            return (
              <UI.Button
                key={path}
                {...(active ? folderChipSelected : folderChip)}
                onClick={() => onSelectFolder(path)}
              >
                <Folder size={13} color={active ? 'var(--color12)' : 'var(--color10)'} />
                <span {...(active ? folderChipTextSelected : folderChipText)}>{folderBasename(path)}</span>
              </UI.Button>
            )
          })}
          <UI.Button {...folderChip} onClick={onAddFolder}>
            <span {...folderChipText}>Add a folder</span>
          </UI.Button>
          <UI.Button
            {...(selectedFolder === '~' ? folderChipSelected : folderChip)}
            onClick={() => onSelectFolder('~')}
          >
            <span {...(selectedFolder === '~' ? folderChipTextSelected : folderChipText)}>
              Start without a project
            </span>
          </UI.Button>
        </div>
      </div>

      {error ? <span {...errorText}>{error}</span> : null}
    </div>
  )
}

const container = style(column, {
  width: '100%',
  gap: 14,
  paddingInline: CONVERSATION_GUTTER,
})

const headerRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  minHeight: 28,
})

const machineTitle = style(textSize[4], {
  fontWeight: '600',
  color: 'var(--color12)',
})

const ghostButton = style(row, {
  alignItems: 'center',
  gap: 6,
  height: 28,
  paddingInline: 10,
  borderRadius: 7,
  backgroundColor: { default: 'transparent', hover: 'var(--color4)', active: 'var(--color5)' },
})

const ghostButtonText = style(textSize[2], {
  color: 'var(--color11)',
  fontWeight: '500',
})

const providerList = style(column, {
  borderRadius: 10,
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'var(--color4)',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.02), rgba(255, 255, 255, 0.03))',
  overflow: 'hidden',
})

const rowDivider = {
  borderTopWidth: 1,
  borderTopStyle: 'solid' as const,
  borderTopColor: 'var(--color4)',
}

const providerRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  minHeight: 44,
  paddingInline: 12,
  paddingBlock: 8,
  gap: 12,
})

const providerInfo = style(row, {
  alignItems: 'baseline',
  gap: 10,
  minWidth: 0,
  flex: 1,
})

const providerName = style(textSize[3], singleLine, {
  fontWeight: '500',
  color: 'var(--color12)',
})

const providerStatus = style(textSize[2], singleLine, {
  color: 'var(--color9)',
})

const readyTag = style(row, {
  alignItems: 'center',
  gap: 5,
  flexShrink: 0,
})

const readyText = style(textSize[2], {
  color: 'var(--green11)',
  fontWeight: '500',
})

const actionButton = style(row, {
  alignItems: 'center',
  gap: 6,
  height: 28,
  paddingInline: 10,
  borderRadius: 7,
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)', active: 'var(--color6)' },
  flexShrink: 0,
})

const actionButtonText = style(textSize[2], {
  color: 'var(--color12)',
  fontWeight: '500',
})

const folderSection = style(column, {
  gap: 8,
})

const sectionLabel = style(textSize[2], {
  color: 'var(--color10)',
  fontWeight: '500',
})

const folderRow = style(row, {
  flexWrap: 'wrap',
  gap: 4,
  marginLeft: -10,
})

const folderChip = style(row, {
  alignItems: 'center',
  gap: 6,
  height: 36,
  paddingInline: 10,
  borderRadius: 8,
  backgroundColor: { default: 'transparent', hover: 'var(--color4)', active: 'var(--color5)' },
})

const folderChipSelected = style(folderChip, {
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)', active: 'var(--color6)' },
})

const folderChipText = style(textSize[2], singleLine, {
  color: 'var(--color11)',
  fontWeight: '500',
})

const folderChipTextSelected = style(folderChipText, {
  color: 'var(--color12)',
})

const errorText = style(textSize[2], {
  color: 'var(--red10)',
})

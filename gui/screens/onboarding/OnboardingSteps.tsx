import { style } from 'one'
import * as UI from 'one/ui'
import type { ReactNode } from 'react'
import {
  anyProviderReady,
  folderLabel,
  folderOptions,
  HOME_FOLDER,
  ONBOARDING_COPY,
  ONBOARDING_STEPS,
  providerSetupState,
  setupProviders,
  type OnboardingStepId,
} from '~/features/onboarding/onboardingModel'
import type { ProviderSetupRow } from '~/features/tm/fleetPolicy'
import type { MachineRow } from '~/features/tm/zeroSchema'
import type { LocalDaemonStartup } from '~/features/tm/localDaemonStartup'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { isLoopbackDaemonUrl } from '~/features/tm/localDaemonToken'
import { usePhonePairing } from '~/features/tm/cloud/usePhonePairing'
import { PhonePairing, pairingHint } from '~/screens/PhonePairing'
import { Check, Folder } from '~/interface/icons/lucide'
import { column, row, singleLine, textSize } from '~/interface/layout'
import type { DialogAction } from '~/interface/tm/dialogTypes'
import { displayFolderPath } from '~/interface/tm/folderBrowserState'
import '~/interface/tm/dialog.css'
import { DialogActions } from '~/ui/DialogActions'
import { NEW_CHAT_INSET } from '~/interface/tm/style'
import { useProviderSetup } from './useProviderSetup'

export function OnboardingStep({ step, title, lead, children, skip, primary }: {
  step: OnboardingStepId
  title: string
  lead: string
  children?: ReactNode
  skip?: DialogAction
  primary?: DialogAction
}) {
  const index = ONBOARDING_STEPS.indexOf(step)
  return (
    <div {...frame} data-testid={`onboarding-step-${step}`}>
      <div {...heading}>
        <span {...titleText}>{title}</span>
        <span {...leadText}>{lead}</span>
      </div>
      {children}
      <div {...footer}>
        <DialogActions leading={skip} primary={primary} />
      </div>
      <div {...dots} aria-label={`Step ${index + 1} of ${ONBOARDING_STEPS.length}`}>
        {ONBOARDING_STEPS.map((id) => <div key={id} {...(id === step ? dotActive : dot)} />)}
      </div>
    </div>
  )
}

export function DaemonStartupStep({ startup }: {
  startup: Exclude<LocalDaemonStartup, { status: 'running' }>
}) {
  if (startup.status === 'installing') return <div {...frame}><span {...leadText}>Starting Team Machine…</span></div>

  const move = startup.status === 'move'
  return (
    <OnboardingStep
      step="agents"
      title="Team Machine couldn't start"
      lead={move ? 'Team Machine needs to be in Applications to run in the background. It will reopen there after the move.' : startup.reason}
      primary={move ? { label: 'Move to Applications', onPress: startup.move } : { label: 'Try Again', onPress: startup.retry }}
    />
  )
}

export function AgentsStep({ machine, providers, onContinue }: {
  machine: MachineRow | undefined
  providers: readonly ProviderSetupRow[]
  onContinue: () => void
}) {
  const setup = useProviderSetup(machine)
  const rows = setupProviders(providers)
  const ready = anyProviderReady(rows)
  return (
    <OnboardingStep
      step="agents"
      title={ONBOARDING_COPY.agents.title}
      lead={ONBOARDING_COPY.agents.lead(machine?.label)}
      skip={ready ? undefined : { label: 'Skip', onPress: onContinue }}
      primary={{ label: 'Continue', onPress: onContinue, disabled: !ready }}
    >
      <div {...list}>
        {rows.map((provider) => {
          const state = providerSetupState(provider)
          const busy = setup.busyId === provider.id
          return (
            <div key={provider.id} {...listRow}>
              <span {...rowTitle}>{provider.label}</span>
              {state === 'ready' ? (
                <span {...readyTag}>
                  <Check size={14} color="var(--green11)" />
                  <span {...readyText}>Ready</span>
                </span>
              ) : (
                <UI.Button
                  {...rowButton}
                  disabled={!!setup.busyId && !(busy && setup.cancellable)}
                  onClick={() => void setup.activate(provider, state)}
                >
                  <span {...rowButtonText}>{busy ? setup.busyLabel : state === 'install' ? 'Install' : 'Sign In'}</span>
                </UI.Button>
              )}
            </div>
          )
        })}
        {rows.length === 0 ? <span {...emptyText}>{setup.checking ? 'Checking…' : 'Looking for agents on this machine…'}</span> : null}
      </div>
      {setup.error ? <span {...errorText}>{setup.error}</span> : null}
    </OnboardingStep>
  )
}

export function FolderStep({ folder, home, recentFolders, onSelect, onChoose, onContinue }: {
  folder: string
  home: string | undefined
  recentFolders: readonly string[]
  onSelect: (path: string) => void
  onChoose: () => void
  onContinue: () => void
}) {
  const options = folderOptions(recentFolders)
  return (
    <OnboardingStep
      step="folder"
      title={ONBOARDING_COPY.folder.title}
      lead={ONBOARDING_COPY.folder.lead}
      primary={{ label: 'Continue', onPress: onContinue }}
    >
      <div {...list} role="radiogroup">
        {options.map((path) => {
          const selected = folder === path
          return (
            <UI.Button key={path} {...(selected ? choiceSelected : choice)} role="radio" aria-checked={selected} onClick={() => onSelect(path)}>
              <Folder size={15} color={selected ? 'var(--color12)' : 'var(--color10)'} />
              <span {...rowTitle}>{folderLabel(path)}</span>
              {path !== HOME_FOLDER ? <span {...pathText}>{displayFolderPath(path, home)}</span> : null}
              {selected ? <span {...trailing}><Check size={14} color="var(--color12)" /></span> : null}
            </UI.Button>
          )
        })}
        {folder !== HOME_FOLDER && !options.includes(folder) ? (
          <div {...choiceSelected}>
            <Folder size={15} color="var(--color12)" />
            <span {...rowTitle}>{folderLabel(folder)}</span>
            <span {...pathText}>{displayFolderPath(folder, home)}</span>
            <span {...trailing}><Check size={14} color="var(--color12)" /></span>
          </div>
        ) : null}
        <UI.Button {...choice} onClick={onChoose}>
          <span {...chooseText}>Choose Folder…</span>
        </UI.Button>
      </div>
    </OnboardingStep>
  )
}

export function PhoneStep({ onContinue }: { onContinue: () => void }) {
  const local = isLoopbackDaemonUrl(useTeamMachineConnectionValue().url)
  const pairing = usePhonePairing()
  const approving = local && !!pairing.pending
  const done = !approving && (!local || !!pairing.qr || pairing.approved)
  return (
    <OnboardingStep
      step="phone"
      title="Pair your phone"
      lead={local ? pairingHint(pairing) : 'Open Settings → Connection → Pair a phone on the computer you want to pair.'}
      skip={done ? undefined : { label: 'Skip', onPress: onContinue }}
      primary={approving ? undefined : done ? { label: 'Continue', onPress: onContinue } : {
        label: pairing.busy ? 'Preparing…' : 'Show QR Code',
        disabled: pairing.busy,
        onPress: pairing.showCode,
      }}
    >
      {local ? <PhonePairing pairing={pairing} /> : null}
    </OnboardingStep>
  )
}

const frame = style(column, { paddingInline: NEW_CHAT_INSET, gap: 20 })
const heading = style(column, { gap: 6 })
const titleText = style(textSize[6], { fontWeight: '600', color: 'var(--color12)' })
const leadText = style(textSize[3], { color: 'var(--color11)' })
const list = style(column, { gap: 2 })
const listRow = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 12, minHeight: 44 })
const rowTitle = style(textSize[3], singleLine, { fontWeight: '500', color: 'var(--color12)' })
const pathText = style(textSize[2], singleLine, { flex: 1, minWidth: 0, color: 'var(--color9)' })
const rowButton = style(row, {
  alignItems: 'center',
  height: 30,
  paddingInline: 12,
  borderRadius: 8,
  flexShrink: 0,
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)', active: 'var(--color6)' },
})
const rowButtonText = style(textSize[2], { fontWeight: '500', color: 'var(--color12)' })
const readyTag = style(row, { alignItems: 'center', gap: 5, flexShrink: 0 })
const readyText = style(textSize[2], { fontWeight: '500', color: 'var(--green11)' })
const choice = style(row, {
  alignItems: 'center',
  gap: 10,
  minHeight: 40,
  paddingInline: 10,
  marginInline: -10,
  borderRadius: 8,
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})
const choiceSelected = style(choice, { backgroundColor: { default: 'var(--color4)', hover: 'var(--color4)', active: 'var(--color5)' } })
const trailing = style(row, { marginLeft: 'auto', flexShrink: 0 })
const chooseText = style(textSize[3], { color: 'var(--color11)' })
const emptyText = style(textSize[2], { color: 'var(--color10)', minHeight: 44, alignContent: 'center' })
const errorText = style(textSize[2], { color: 'var(--red10)' })
const footer = style(row, { alignItems: 'center', gap: 8 })
const dots = style(row, { justifyContent: 'center', gap: 6 })
const dot = style({ width: 6, height: 6, borderRadius: 3, backgroundColor: 'var(--color6)' })
const dotActive = style(dot, { backgroundColor: 'var(--color11)' })

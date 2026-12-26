import { useEffect, useRef, useState } from 'react'
import { invitationLink, promptToJoin, useMachineChanges as useCommands } from '../tm/useMachineChanges'
import { FIXTURE_ONLY } from '../tm/storeConfig'
import { useMachineConfigCatalogRow } from '../workspace/useWorkspace'
import { IS_MOBILE } from '~/features/tm/platform'
import { Alert } from '~/interface/platform/alert'
import { shareContent } from '~/interface/platform/shareContent'
import { copyText } from '~/interface/platform/siteActions'
import type { FlowStep } from './flowStep'

export const ADD_MACHINE = 'Add a Mac'

type Invite = { phase: 'idle' | 'creating' | 'waiting' | 'joined' | 'expired' | 'failed'; link?: string; label?: string; message?: string }

function useMachineInvite() {
  const [state, setState] = useState<Invite>({ phase: 'idle' })
  const { invite, status } = useCommands()
  const current = useRef<{ stop?: () => void } | undefined>(undefined)
  function stop() {
    current.current?.stop?.()
    current.current = undefined
  }
  useEffect(() => stop, [])
  return {
    state,
    async create() {
      stop()
      const attempt: { stop?: () => void } = {}
      current.current = attempt
      if (FIXTURE_ONLY) {
        setState({ phase: 'failed', message: 'This is the demo. Connect your computer to add a Mac.' })
        return
      }
      setState({ phase: 'creating' })
      const result = await invite()
      if (current.current !== attempt) {
        if (result) void status(result.token, true)
        return
      }
      if (!result) {
        setState({ phase: 'failed', message: 'Could not create an invitation. Check the connection to your fleet.' })
        return
      }
      attempt.stop = () => { void status(result.token, true) }
      const link = invitationLink(result.link)
      setState({ phase: 'waiting', link })
      const response = await status(result.token)
      if (current.current !== attempt) return
      current.current = undefined
      setState(response?.label ? { phase: 'joined', label: response.label }
        : Date.now() >= result.expires_at_ms ? { phase: 'expired' }
        : { phase: 'failed', message: 'Lost the connection. Make a new invitation.' })
    },
    cancel() { stop(); setState({ phase: 'idle' }) },
  }
}

export function useAddMachine() {
  const { state, create, cancel } = useMachineInvite()
  const { join } = useCommands()
  const [open, setOpen] = useState(false)
  const [copied, setCopied] = useState(false)
  const close = () => {
    cancel()
    setOpen(false)
  }
  const again = { label: 'New link', run: create }
  const steps: Record<Invite['phase'], () => FlowStep> = {
    idle: () => ({ title: ADD_MACHINE }),
    creating: () => ({ title: ADD_MACHINE, detail: 'Making a link.', busy: true }),
    waiting: () => ({
      title: ADD_MACHINE,
      detail: 'Open this link on the other computer with Team Machine installed. The link works once.',
      link: state.link,
      busy: true,
      action: {
        label: IS_MOBILE ? 'Share link' : copied ? 'Copied' : 'Copy link',
        run: () => void (IS_MOBILE ? shareContent({ url: state.link! }) : copyText(state.link!).then(setCopied)),
      },
    }),
    joined: () => ({ title: `${state.label} joined`, detail: 'The computer is paired.', done: true, action: { label: 'Done', run: close } }),
    expired: () => ({ title: 'The link expired', detail: 'Make a new one to add your Mac.', action: again }),
    failed: () => ({ title: 'Couldn’t add the Mac', detail: state.message, action: again }),
  }
  return {
    open,
    step: steps[state.phase](),
    join: () => promptToJoin(join),
    begin() { setCopied(false); setOpen(true); create() },
    close,
  }
}

export type MachineVersion = { version: string; state: 'unknown' | 'current' | 'behind' | 'updating' }

export function useMachineChanges(machineId: string) {
  const commands = useCommands()
  const { row } = useMachineConfigCatalogRow(machineId, undefined)
  const release = row?.fleet_configuration?.release
  const latest = row?.fleet_configuration?.local_status?.latest_release
  const version: MachineVersion = {
    version: release ?? (row ? 'Source build' : 'Unknown'),
    state: commands.pending === 'update' ? 'updating'
      : !release || !latest ? 'unknown' : release === latest ? 'current' : 'behind',
  }
  useEffect(() => {
    if (commands.error) Alert.alert('Couldn’t change this machine', commands.error)
  }, [commands.error])
  return {
    version,
    update: () => commands.update(machineId),
    rename(label: string) {
      Alert.prompt('Rename this Mac', 'Every device shows the new name.', [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Rename', isPreferred: true, onPress: (next) => {
          if (next?.trim() && next.trim() !== label) void commands.rename(machineId, next.trim())
        } },
      ], 'plain-text', label)
    },
  }
}

export const versionText = ({ version, state }: MachineVersion) => state === 'updating' ? 'Updating…' : state === 'current' ? `${version}, up to date` : version

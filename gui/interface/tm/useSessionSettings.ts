import { useCallback, useEffect, useMemo, useState } from 'react'
import type { ApiRunnerOptionValue } from '~/features/tm/api'
import { runnerOptionOverridesForValues } from '~/features/tm/runnerOptions'
import { runnerSpeedOptions, sessionServiceTier } from '~/features/tm/sessionSpeed'
import { useTeamMachineCommands } from '~/features/tm/store'
import { useAgentCatalog } from '~/features/tm/useAgentCatalog'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { confirmLiveChange } from './confirmLiveChange'
import { confirmSessionSpeed } from './SessionSpeedMark'

// a running chat's settings and how to change them, for its model chip and its speed bolt
export function useSessionSettings(session: SessionRow, onError?: (message: string) => void) {
  const { catalog } = useAgentCatalog(session.machine_id ?? undefined, session.project_id ?? undefined)
  const commands = useTeamMachineCommands()
  const [updating, setUpdating] = useState(false)

  useEffect(() => {
    setUpdating(false)
  }, [session.id])

  const runner = useMemo(
    () => catalog.runners.runners.find((candidate) => candidate.id === session.runner),
    [catalog.runners.runners, session.runner],
  )
  const optionValues = session.runner_options ?? {}
  const selectedOptions = { ...runner?.defaults, ...optionValues }
  const selectedModel = typeof selectedOptions.model === 'string' ? selectedOptions.model : session.model
  const speedOptions = runnerSpeedOptions(runner, { ...selectedOptions, ...(selectedModel ? { model: selectedModel } : {}) })
  const speed = sessionServiceTier({ runner_options: optionValues, launch_account: session.launch_account })
    ?? String(runner?.defaults['service-tier'] ?? 'default')

  const update = useCallback((settings: Parameters<typeof commands.updateSessionSettings>[1]) => {
    setUpdating(true)
    void commands.updateSessionSettings(session, settings)
      .catch((error) => onError?.(error instanceof Error ? error.message : String(error)))
      .finally(() => setUpdating(false))
  }, [commands, onError, session])

  const applySettings = useCallback((runner: string, options: Record<string, ApiRunnerOptionValue>) => {
    confirmLiveChange(session, (interrupt) => update({ runner, options, interrupt }))
  }, [session, update])

  const changeSpeed = (next: string) => {
    if (!runner || updating || next === speed) return
    const options = runnerOptionOverridesForValues(runner, { ...optionValues, 'service-tier': next })
    if (options) confirmSessionSpeed(next, () => applySettings(runner.id, options))
  }

  return { catalog, commands, runner, optionValues, selectedOptions, selectedModel, speedOptions, speed, changeSpeed, applySettings, update, updating }
}

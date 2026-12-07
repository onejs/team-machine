import { One } from 'one'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import type { ApiAgentCatalog, ApiResolvedRunnerSchema, ApiRunner } from '~/features/tm/api'
import { launchEfforts, launchModels, launchProviders, recipeFor } from '~/features/tm/catalogProfiles'
import {
  runnerOptionOverridesForValues,
  runnerOptionOverridesWithChange,
} from '~/features/tm/runnerOptions'
import { effortDisplayLabel, modelDisplayLabel } from '~/features/tm/spawnModel'
import { runnerSpeedOptions, sessionServiceTier } from '~/features/tm/sessionSpeed'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useTeamMachineCommands } from '~/features/tm/store'

// the one place that reads a live session's launch recipe and writes a new one.
// the derivation, availability rules and write path live here so every surface
// that changes a model means the same thing.

export type LaunchOptionRow = { id: string; label: string }

export type SessionLaunchSelection = {
  runner?: ApiRunner
  provider?: string
  model?: string
  effort?: string
  serviceTier: string
  modelOptions: LaunchOptionRow[]
  effortOptions: LaunchOptionRow[]
  providerLabel?: string
  modelLabel: string
  effortLabel: string
  speedOptions: LaunchOptionRow[]
  updating: boolean
  disabled: boolean
  ready: boolean
  changeRecipe: (selection: { provider: string; model?: string; effort?: string }) => void
  changeServiceTier: (serviceTier: string) => void
  // the send path has to refuse while a settings handoff is in flight, so the
  // guard lives with the writer rather than being duplicated by each caller.
  //
  // A getter, not the ref itself. The React Compiler treats an object holding a
  // ref as a ref, so returning one here made every read of this hook's result a
  // ref-during-render access and bailed the entire calling component. Callers
  // only ever check this at send time, which is exactly what a function expresses.
  isInFlight: () => boolean
}

export function useSessionLaunchSelection({
  session,
  catalog,
  catalogError,
  catalogLoading,
}: {
  session?: SessionRow
  catalog: ApiAgentCatalog
  catalogError: string
  catalogLoading: boolean
}): SessionLaunchSelection {
  const commands = useTeamMachineCommands()
  const inFlightRef = useRef(false)
  const isInFlight = useCallback(() => inFlightRef.current, [])
  const [updating, setUpdating] = useState(false)
  const sessionId = session?.id

  useEffect(() => {
    setUpdating(false)
  }, [sessionId])

  const runner = useMemo(
    () => catalog.runners.runners.find((candidate) => candidate.id === session?.runner),
    [catalog.runners.runners, session?.runner]
  )
  const optionValues = useMemo(() => session?.runner_options ?? {}, [session?.runner_options])

  const provider = runner?.presentation.provider
  const selectedOptions = { ...runner?.defaults, ...optionValues }
  const model = typeof selectedOptions.model === 'string' ? selectedOptions.model : undefined
  const effort = typeof selectedOptions.effort === 'string' ? selectedOptions.effort : undefined
  const serviceTier = sessionServiceTier({ runner_options: optionValues, launch_account: session?.launch_account })
    ?? runner?.defaults['service-tier'] ?? 'default'
  const modelOptions = provider ? launchModels(catalog, provider) : []
  const catalogEfforts = provider ? launchEfforts(catalog, provider, model) : []
  const effortOptions = catalogEfforts.length
    ? catalogEfforts
    : effortOptionsFromSchema(session?.runner_schema)
  const speedOptions = runnerSpeedOptions(runner, selectedOptions)
  const providerLabel = provider
    ? launchProviders(catalog).find((candidate) => candidate.id === provider)?.label ?? provider
    : undefined
  const modelLabel = modelOptions.find((option) => option.id === model)?.label
    ?? (model ? modelDisplayLabel(model) : 'Default')
  const effortLabel = effortOptions.find((option) => option.id === effort)?.label
    ?? effortDisplayLabel(effort)
    ?? 'Default'

  const updateLiveSettings = useCallback(
    async (nextRunner: string, options: Record<string, string | boolean>, failureTitle: string) => {
      if (!session || inFlightRef.current) return
      inFlightRef.current = true
      setUpdating(true)
      try {
        await commands.updateSessionSettings(session, { runner: nextRunner, options })
        void One.Haptics.impact('soft')
      } catch (error) {
        void One.Haptics.impact('soft')
        Alert.alert(failureTitle, error instanceof Error ? error.message : String(error))
      }
      inFlightRef.current = false
      setUpdating(false)
    },
    [commands, session]
  )

  const changeRecipe = useCallback(
    (selection: { provider: string; model?: string; effort?: string }) => {
      if (!runner) return
      // the daemon refuses a harness change on a live session
      // (commands/session_settings.rs: "changing to the X harness requires a new
      // session"), so a cross-provider selection can never be honored here.
      if (selection.provider !== runner.presentation.provider) {
        Alert.alert('Start a new session to switch harnesses')
        return
      }
      const currentModel = optionValues.model ?? runner.defaults.model
      const currentEffort = optionValues.effort ?? runner.defaults.effort
      const currentRunnerMatches = (!selection.model || selection.model === currentModel)
        && (!selection.effort || selection.effort === currentEffort)
      const recipe = currentRunnerMatches
        ? {
            id: runner.id,
            available: runner.available,
            unavailableReason: runner.unavailable_reason ?? undefined,
          }
        : recipeFor(catalog, selection)
      if (!recipe?.available) {
        Alert.alert('Recipe unavailable', recipe?.unavailableReason || 'No configured recipe matches this selection.')
        return
      }
      const nextRunner = catalog.runners.runners.find((candidate) => candidate.id === recipe.id)
      const tier = optionValues['service-tier'] ?? runner.defaults['service-tier']
      let requestedOptions: Record<string, string | boolean> = typeof tier === 'string'
        && nextRunner?.options['service-tier']?.type === 'enum'
        ? { 'service-tier': tier }
        : {}
      if (nextRunner && selection.model) {
        requestedOptions = runnerOptionOverridesWithChange(
          nextRunner,
          requestedOptions,
          'model',
          selection.model,
        )
      }
      if (nextRunner && selection.effort) {
        requestedOptions = runnerOptionOverridesWithChange(
          nextRunner,
          requestedOptions,
          'effort',
          selection.effort,
        )
      }
      const nextOptions = nextRunner
        ? runnerOptionOverridesForValues(nextRunner, requestedOptions)
        : undefined
      if (!nextRunner || !nextOptions) {
        Alert.alert('Recipe unavailable', 'No configured recipe matches this selection.')
        return
      }
      void updateLiveSettings(recipe.id, nextOptions, 'Could not change session model')
    },
    [catalog, optionValues, runner, updateLiveSettings]
  )

  const changeServiceTier = useCallback(
    (nextTier: string) => {
      if (!runner || nextTier === serviceTier) return
      const options = runnerOptionOverridesForValues(runner, { ...optionValues, 'service-tier': nextTier })
      if (options) void updateLiveSettings(runner.id, options, 'Could not change speed')
    },
    [optionValues, runner, serviceTier, updateLiveSettings]
  )

  return {
    runner,
    provider,
    model,
    effort,
    serviceTier: String(serviceTier),
    modelOptions,
    effortOptions,
    providerLabel,
    modelLabel,
    effortLabel,
    speedOptions,
    updating,
    disabled: updating || catalogLoading || !!catalogError,
    ready: !!runner && !!provider,
    changeRecipe,
    changeServiceTier,
    isInFlight,
  }
}

function effortOptionsFromSchema(
  schema: ApiResolvedRunnerSchema | null | undefined,
): LaunchOptionRow[] {
  const values = schema?.options.effort?.values
  if (!values?.length) return []
  return values.flatMap((choice) => {
    if (typeof choice.value !== 'string' || !choice.value.trim()) return []
    const id = choice.value.trim().toLowerCase()
    return [{ id, label: effortDisplayLabel(id, choice.label) ?? choice.value }]
  })
}

import { memo, useCallback, useEffect, useMemo, useState } from 'react'
import type { ApiRunnerOptionValue } from '~/features/tm/api'
import { useAgentCatalog } from '~/features/tm/useAgentCatalog'
import { useTeamMachineCommands } from '~/features/tm/store'
import { launchEfforts, launchModels, recipeFor } from '~/features/tm/catalogProfiles'
import {
  runnerOptionOverridesForValues,
  runnerOptionOverridesWithChange,
} from '~/features/tm/runnerOptions'
import { effortDisplayLabel, modelFullLabel } from '~/features/tm/spawnModel'
import { runnerApprovalOptions, runnerSpeedOptions, sessionServiceTier } from '~/features/tm/sessionSpeed'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { startVoiceMode, stopVoiceMode, useVoiceMode, VOICE_SERVICES } from '~/features/voice/voiceMode'
import { HarnessLogo } from './modelLogos'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { useIsHardwareSkin } from '~/interface/skins/skinPref'
import { ChevronDown } from '~/interface/icons/lucide'
import { RecipeMenu, type RecipeMenuSetting } from './RecipeMenu'
import { formatMinutes, throttleMinutes } from './chatControlOptions'
import { showToast } from '../platform/toast'
import { confirmLiveChange } from './confirmLiveChange'
import { confirmSessionSpeed, SessionSpeedMark } from './SessionSpeedMark'
import { COMPOSER_CHIP_FONT_SIZE, COMPOSER_GLYPH, COMPOSER_PILL_HEIGHT } from './style'
import { toolbarLabel, toolbarPill, toolbarStaticPill, toolbarValue } from './composerToolbar'
import { One, style } from 'one'
import { row } from '~/interface/layout'

// a narrow composer wraps the effort, then the model name, out of sight below the chip
const wrapOut = { flexShrink: 1, flexWrap: 'wrap', alignContent: 'flex-start', overflow: 'hidden' } as const
const chip = style(toolbarPill, wrapOut)
const staticChip = style(toolbarStaticPill, wrapOut)
const logoSlot = style(row, { height: COMPOSER_PILL_HEIGHT, alignItems: 'center', flexShrink: 0 })
// the composer shows the chip as plain text beside send
const plainChip = style(toolbarStaticPill, wrapOut, { paddingLeft: 4, paddingRight: 4 })
const plainLabel = style(toolbarLabel, { fontSize: COMPOSER_CHIP_FONT_SIZE })
const plainValue = style(plainLabel, { color: 'var(--color12)', fontWeight: '500' })
const logoFace = style(row, { alignItems: 'center', justifyContent: 'center', flexShrink: 0 })

// the composer's model chip face: harness logo, model, effort and speed
export function ModelChipLabel({ harness, model, effort, mode, speed, hasChoice, dimmed = false, plain = false }: {
  harness?: string
  model: string
  effort?: string
  // named only when it is not the usual one
  mode?: string
  speed?: string
  hasChoice: boolean
  dimmed?: boolean
  plain?: boolean
}) {
  return (
    <div
      {...(plain ? plainChip : hasChoice ? chip : staticChip)}
      data-testid="composer-model-chip"
      style={{ opacity: dimmed ? 0.55 : 1 }}
    >
      <span {...logoSlot}>
        <HarnessLogo harness={harness} size={plain ? COMPOSER_GLYPH + 2 : COMPOSER_GLYPH} color="color10" />
      </span>
      <span {...(plain ? plainValue : toolbarValue)}>{model}</span>
      {effort ? <span {...(plain ? plainLabel : toolbarLabel)}>{effort}</span> : null}
      {mode ? <span {...(plain ? plainLabel : toolbarLabel)}>{mode}</span> : null}
      {speed === 'fast' || speed === 'ultrafast' ? <SessionSpeedMark speed={speed} size={COMPOSER_GLYPH - 2} /> : null}
      {hasChoice ? <ChevronDown size={12} color="color10" /> : null}
    </div>
  )
}

// changes apply to the running session. a compact composer passes `logo` and shows
// only the harness mark in its leading slot.
export const ComposerModelChip = memo(function ComposerModelChip({
  session,
  onError,
  logo,
  color = 'color10',
}: {
  session: SessionRow
  onError?: (message: string) => void
  logo?: { width: number; height: number }
  color?: string
}) {
  const catalog = useAgentCatalog(session.machine_id ?? undefined, session.project_id ?? undefined)
  const commands = useTeamMachineCommands()
  const hardwareSkin = useIsHardwareSkin()
  const [updating, setUpdating] = useState(false)

  useEffect(() => {
    setUpdating(false)
  }, [session.id])

  const runner = useMemo(
    () => catalog.catalog.runners.runners.find((candidate) => candidate.id === session.runner),
    [catalog.catalog.runners.runners, session.runner],
  )
  const optionValues = session.runner_options ?? {}
  const provider = runner?.presentation.provider
  const selectedOptions = { ...runner?.defaults, ...optionValues }
  const selectedModel = typeof selectedOptions.model === 'string' ? selectedOptions.model : session.model
  const selectedEffort = typeof selectedOptions.effort === 'string' ? selectedOptions.effort : session.effort
  const modelOptions = provider ? launchModels(catalog.catalog, provider) : []
  const effortOptions = provider ? launchEfforts(catalog.catalog, provider, selectedModel ?? undefined) : []
  const speedOptions = runnerSpeedOptions(runner, { ...selectedOptions, ...(selectedModel ? { model: selectedModel } : {}) })
  const speed = sessionServiceTier({ runner_options: optionValues, launch_account: session.launch_account })
    ?? String(runner?.defaults['service-tier'] ?? 'default')

  const approvalOptions = runnerApprovalOptions(runner, selectedOptions)
  const approval = typeof selectedOptions.approval === 'string' ? selectedOptions.approval : undefined

  const modelName = selectedModel ? modelFullLabel(selectedModel) : session.harness || 'agent'
  const effortName = effortDisplayLabel(selectedEffort)

  const applySettings = useCallback((runner: string, options: Record<string, ApiRunnerOptionValue>) => {
    confirmLiveChange(session, (interrupt) => {
      setUpdating(true)
      void commands.updateSessionSettings(session, { runner, options, interrupt })
        .catch((error) => onError?.(error instanceof Error ? error.message : String(error)))
        .finally(() => setUpdating(false))
    })
  }, [commands, onError, session])

  const changeSpeed = (next: string) => {
    if (!runner || updating || next === speed) return
    const options = runnerOptionOverridesForValues(runner, { ...optionValues, 'service-tier': next })
    if (options) confirmSessionSpeed(next, () => applySettings(runner.id, options))
  }

  // a running chat switches at once, so there is no turn to wait for
  const changeApproval = (next: string) => {
    if (!runner || updating || next === approval) return
    setUpdating(true)
    void commands.updateSessionSettings(session, { runner: runner.id, options: { ...optionValues, approval: next } })
      .catch((error) => onError?.(error instanceof Error ? error.message : String(error)))
      .finally(() => setUpdating(false))
  }

  const changeRecipe = useCallback(
    (selection: { model?: string; effort?: string }) => {
      if (!runner || updating) return
      const currentModel = optionValues.model ?? runner.defaults.model
      const currentEffort = optionValues.effort ?? runner.defaults.effort
      const unchanged =
        (!selection.model || selection.model === currentModel)
        && (!selection.effort || selection.effort === currentEffort)
      if (unchanged) return
      const recipe = recipeFor(catalog.catalog, {
        provider: runner.presentation.provider,
        model: selection.model ?? (typeof currentModel === 'string' ? currentModel : undefined),
        effort: selection.effort ?? (typeof currentEffort === 'string' ? currentEffort : undefined),
      })
      if (!recipe?.available) {
        onError?.(recipe?.unavailableReason || 'No configured recipe matches this selection.')
        return
      }
      const nextRunner = catalog.catalog.runners.runners.find((candidate) => candidate.id === recipe.id)
      const tier = optionValues['service-tier'] ?? runner.defaults['service-tier']
      let requested: Record<string, ApiRunnerOptionValue> = typeof tier === 'string'
        && nextRunner?.options['service-tier']?.type === 'enum'
        ? { 'service-tier': tier }
        : {}
      if (nextRunner && selection.model) {
        requested = runnerOptionOverridesWithChange(nextRunner, requested, 'model', selection.model)
      }
      if (nextRunner && selection.effort) {
        requested = runnerOptionOverridesWithChange(nextRunner, requested, 'effort', selection.effort)
      }
      const nextOptions = nextRunner
        ? runnerOptionOverridesForValues(nextRunner, requested)
        : undefined
      if (!nextRunner || !nextOptions) {
        onError?.('No configured recipe matches this selection.')
        return
      }
      applySettings(nextRunner.id, nextOptions)
    },
    [applySettings, catalog.catalog, onError, optionValues, runner, updating],
  )

  // claude's fast mode is a toggle inside the harness with no state we can read
  const fastMode = session.harness === 'claude' && /opus|fable/i.test(selectedModel ?? '')
  const actions = fastMode
    ? [{ id: 'fast-mode', label: 'Fast Mode', onSelect: () => {
        void commands.sendMessageToSession(session.id, '/fast')
          .catch((error) => onError?.(error instanceof Error ? error.message : String(error)))
      } }]
    : []
  const controls = session.chat_controls
  const voice = useVoiceMode()
  const voiceSetting: RecipeMenuSetting[] = One.platform === 'ios' ? [{
    key: 'voice',
    label: 'Voice Mode',
    options: [...VOICE_SERVICES, { id: 'off', label: 'Off' }],
    value: voice?.sessionId === session.id ? voice.service : 'off',
    onChange: (id) => {
      const service = VOICE_SERVICES.find((candidate) => candidate.id === id)
      if (service) startVoiceMode(session.id, service.id)
      else stopVoiceMode()
    },
  }] : []
  const settings: RecipeMenuSetting[] = [...(approvalOptions.length > 1 ? [{
    key: 'mode',
    label: 'Mode',
    options: approvalOptions,
    value: approval,
    onChange: changeApproval,
  }] : []), ...voiceSetting, ...(controls ? [{
    key: 'throttle',
    label: 'Throttle',
    options: throttleMinutes.map((minutes) => ({ id: String(minutes), label: formatMinutes(minutes) })),
    value: controls.next_wake ? undefined : String(controls.throttle_ms / 60_000),
    onChange: (id: string) => {
      void commands.setSessionThrottle(session.id, Number(id)).catch((error) => {
        showToast('Could not set throttle', { type: 'error', description: error instanceof Error ? error.message : String(error) })
      })
    },
  }] : [])]
  const hasChoice = modelOptions.length > 1 || effortOptions.length > 1 || speedOptions.length > 1 || settings.length > 0 || actions.length > 0
  const label = logo ? (
    <span {...logoFace} style={{ width: logo.width, height: logo.height, opacity: updating ? 0.55 : 1 }} data-testid="composer-model-chip">
      <HarnessLogo harness={session.harness} size={18} color={color} />
    </span>
  ) : (
    <ModelChipLabel
      harness={session.harness}
      model={modelName}
      effort={effortName}
      mode={approval === runner?.defaults.approval ? undefined : approvalOptions.find((option) => option.id === approval)?.label}
      speed={speed}
      hasChoice={hasChoice}
      dimmed={updating}
      plain
    />
  )

  if (logo && !hasChoice) return null
  const chip = updating || !hasChoice ? label : (
    <RecipeMenu
      trigger={label}
      triggerClassName="tm-menu-trigger"
      triggerLabel={effortName ? `Model ${modelName}, ${effortName} effort` : `Model ${modelName}`}
      side="top"
      modelGroups={modelOptions.length > 1 ? [{ label: 'Model', options: modelOptions }] : []}
      model={selectedModel ?? undefined}
      onModel={(model) => changeRecipe({ model, effort: typeof selectedEffort === 'string' ? selectedEffort : undefined })}
      efforts={effortOptions}
      effort={typeof selectedEffort === 'string' ? selectedEffort : undefined}
      onEffort={(effort) => changeRecipe({ model: selectedModel ?? undefined, effort })}
      speeds={speedOptions}
      speed={speed}
      onSpeed={changeSpeed}
      settings={settings}
      actions={actions}
    />
  )
  // the tactile skins seat the compact chip in a key; it draws only when the chip does
  return logo && hardwareSkin ? <HardwareKeycap as="div">{chip}</HardwareKeycap> : chip
})

import { useContext, useMemo } from 'react'
import { ChevronDown } from '~/interface/icons/lucide'
import { SettingMenu, type RecipeMenuOption } from '~/interface/tm/RecipeMenu'
import { IS_MACOS } from '~/features/tm/platform'
import { useModelSetting, useModelSettings } from '~/features/tm/modelSettings'
import { style } from 'one'
import { row } from '~/interface/layout'
import { SettingsScreenChrome } from './SettingsScreenChrome'
import { NavRow, Row, Section, settingsNote, settingsRowTitle, settingsRowValue, SwitchRow } from './SettingsScreenRows'
import { SettingsPaneContext, useOpenSettingsPage } from './settingsPanes'

const menuRowLabel = style(settingsRowTitle, { flex: 1 })
const menuRowValue = style(row, { alignItems: 'center', gap: 4 })

// one choice from a menu, with the current one at the trailing edge
function MenuRow({ testID, label, options, value, onChange }: {
  testID?: string
  label: string
  options: readonly RecipeMenuOption[]
  value?: string
  onChange: (id: string) => void
}) {
  const current = options.find((option) => option.id === value)?.label ?? 'Choose'
  return (
    <Row testID={testID}>
      <span {...menuRowLabel}>{label}</span>
      <SettingMenu
        triggerLabel={`${label}, ${current}`}
        setting={{ key: label, label, options, value, onChange }}
        trigger={(
          <span {...menuRowValue}>
            <span {...settingsRowValue}>{current}</span>
            <ChevronDown size={13} color="color10" />
          </span>
        )}
      />
    </Row>
  )
}

function ModelsSections() {
  const { providers, startModel, setStartModel, loading, error } = useModelSettings()
  const open = useOpenSettingsPage()
  const offered = useMemo(
    () => providers.flatMap(({ models }) => models.filter((model) => model.enabled).map((model) => ({ id: model.name, label: model.label }))),
    [providers],
  )
  if (!providers.length) {
    return <Section><Row><span {...settingsNote}>{loading ? 'Loading models…' : 'Models unavailable on this machine.'}</span></Row></Section>
  }
  return (
    <>
      <Section>
        <MenuRow testID="settings-start-model" label="New chats start with" options={offered} value={startModel} onChange={setStartModel} />
        {error && <Row><span {...settingsNote}>{error}</span></Row>}
      </Section>
      {providers.map(({ id, label, models }) => (
        <Section key={id} title={label}>
          {models.map((model) => (
            <NavRow
              key={model.name}
              testID={`settings-model-${model.name}`}
              title={model.label}
              value={!model.enabled ? 'Off' : model.efforts.find((effort) => effort.id === model.startsAt)?.label}
              onPress={() => open(`model/${model.name}`)}
            />
          ))}
        </Section>
      ))}
    </>
  )
}

// a page listing every pane links to the models; a selected pane shows them
export function ModelsPane() {
  const open = useOpenSettingsPage()
  const selected = useContext(SettingsPaneContext) !== null
  if (IS_MACOS || selected) return <ModelsSections />
  return <Section><NavRow testID="settings-nav-models" title="Models" onPress={() => open('models')} /></Section>
}

export function ModelsSettings() {
  return <SettingsScreenChrome detailTitle="Models"><ModelsSections /></SettingsScreenChrome>
}

export function ModelSettings({ name }: { name: string }) {
  const { model, change, error } = useModelSetting(name)
  if (!model) return <SettingsScreenChrome detailTitle="Model" parent="models">{null}</SettingsScreenChrome>
  const offered = model.efforts.filter((effort) => effort.offered)
  return (
    <SettingsScreenChrome detailTitle={model.label} parent="models">
      <Section>
        <SwitchRow
          testID="settings-model-offered"
          label="Show in the model menu"
          checked={model.enabled}
          onChange={(enabled) => change({ enabled })}
          error={error}
        />
        {model.enabled && offered.length > 1 ? (
          <MenuRow testID="settings-model-start" label="Starts at" options={offered} value={model.startsAt} onChange={(startsAt) => change({ startsAt })} />
        ) : null}
      </Section>
      {model.enabled && model.efforts.length > 1 ? (
        <Section title="Effort levels" footer="Levels you turn off leave the effort menu for this model.">
          {model.efforts.map((effort) => (
            <SwitchRow
              key={effort.id}
              testID={`settings-model-effort-${effort.id}`}
              label={effort.label}
              checked={effort.offered}
              disabled={effort.offered && offered.length === 1}
              onChange={(next) => change({ effort: effort.id, offered: next })}
            />
          ))}
        </Section>
      ) : null}
    </SettingsScreenChrome>
  )
}

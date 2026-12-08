import { style } from 'one'
import * as UI from 'one/ui'
import { useState } from 'react'
import { IS_MOBILE } from '~/features/tm/platform'
import { column, row, smallButton, textSize } from '~/interface/layout'
import {
  parseVscodeThemeJson,
  setAppThemeId,
  setCustomTheme,
  THEME_PRESETS,
  useAppThemeId,
  useCustomTheme,
  type AppThemeId,
} from '~/theme/tintThemes'
import { NativeChoice } from '~/ui/NativeChoice'
import { PreferenceChoices } from '~/screens/settings/SettingsScreenRows'

// desktop's theme row brings the settings rows' own 14pt inset
const wrap = style(column, IS_MOBILE ? { paddingInline: 16, paddingBlock: 12, gap: 10 } : { paddingBottom: 12, gap: 2 })
const importBlock = style(column, { gap: 8, paddingInline: IS_MOBILE ? 0 : 14 })
const actionsRow = style(row, { alignItems: 'center', gap: 8, flexWrap: 'wrap' })
const quietBtn = style(smallButton, {
  height: 30,
  paddingInline: 10,
  borderRadius: 7,
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.08))',
    hover: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.13))',
  },
})
const btnLabel = style(textSize[2], { color: 'var(--color12)', fontWeight: '500' })
const editorBox = style(column, { gap: 8, paddingTop: 4 })
const jsonInput = style({
  width: '100%',
  minHeight: 96,
  padding: 10,
  borderRadius: 8,
  borderWidth: 0,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
  color: 'var(--color12)',
  fontFamily: 'var(--f-mono, monospace)',
  fontSize: 12,
})
const helperText = style(textSize[2], { color: 'var(--color10)' })
const errorText = style(textSize[2], { color: 'var(--red10)' })

export function ThemeAppearanceControls() {
  const activeId = useAppThemeId()
  const custom = useCustomTheme()
  const [importOpen, setImportOpen] = useState(false)
  const [jsonText, setJsonText] = useState('')
  const [error, setError] = useState('')

  const options: { value: AppThemeId; label: string }[] = [
    ...THEME_PRESETS.map((preset) => ({ value: preset.id, label: preset.name })),
    ...(custom ? [{ value: 'custom' as const, label: `${custom.name} (Imported)` }] : []),
  ]

  const handleImport = () => {
    const parsed = parseVscodeThemeJson(jsonText)
    if ('error' in parsed) {
      setError(parsed.error)
      return
    }
    setError('')
    setCustomTheme(parsed)
    setImportOpen(false)
    setJsonText('')
  }

  return (
    <div {...wrap} data-testid="settings-theme-picker">
      {IS_MOBILE ? (
        <NativeChoice
          label="Theme"
          menu
          options={options}
          selection={activeId}
          onSelect={(next) => setAppThemeId(next as AppThemeId)}
        />
      ) : (
        <PreferenceChoices
          label="Theme"
          options={options.map((option) => ({ title: option.label, selected: option.value === activeId, onPress: () => setAppThemeId(option.value) }))}
        />
      )}

      <div {...importBlock}>
        <div {...actionsRow}>
          <UI.Button {...quietBtn} onClick={() => { setImportOpen((prev) => !prev); setError('') }}>
            <span {...btnLabel}>{importOpen ? 'Cancel import' : 'Import VS Code theme JSON'}</span>
          </UI.Button>
          {custom ? (
            <UI.Button {...quietBtn} onClick={() => setCustomTheme(null)}>
              <span {...btnLabel}>Remove imported theme</span>
            </UI.Button>
          ) : null}
        </div>

        {importOpen ? (
          <div {...editorBox}>
            <span {...helperText}>
              Paste a VS Code color theme JSON (reads editor.background, sideBar.background, editor.foreground, and button/focus accent).
            </span>
            <textarea
              {...jsonInput}
              aria-label="VS Code theme JSON"
              placeholder={'{\n  "name": "Catppuccin Mocha",\n  "type": "dark",\n  "colors": {\n    "editor.background": "#1e1e2e",\n    "editor.foreground": "#cdd6f4",\n    "button.background": "#89b4fa"\n  }\n}'}
              value={jsonText}
              onChange={(event) => setJsonText(event.currentTarget.value)}
            />
            {error ? <span {...errorText} role="alert">{error}</span> : null}
            <div {...actionsRow}>
              <UI.Button {...quietBtn} disabled={!jsonText.trim()} onClick={handleImport}>
                <span {...btnLabel}>Apply theme</span>
              </UI.Button>
            </div>
          </div>
        ) : null}
      </div>
    </div>
  )
}

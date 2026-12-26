import { closeIntercept, useRouter } from 'one'
import { useRef, useState, type ReactNode } from 'react'
import { DialogSurface } from '~/ui/Dialog'
import { CloudSyncScreen } from './CloudSyncScreen'
import { CustomDictionaryScreen } from './CustomDictionaryScreen'
import { SettingsDiagnosticsScreen } from './SettingsDiagnosticsScreen'
import { ModelSettings, ModelsSettings } from './ModelsSettings'
import { AutomationsSettings, StorageSettings } from './SettingsMachine'
import { SettingsScreen } from './SettingsScreen'
import { SupportScreen } from './SupportScreen'
import { TelegramSettingsScreen } from './TelegramSettingsScreen'
import { SettingsInDialog } from './settingsPanes'

// the pages app/settings/ routes to, as the dialog shows them
const PAGES: Record<string, () => ReactNode> = {
  about: () => <SettingsScreen subpage="about" />,
  appearance: () => <SettingsScreen subpage="appearance" />,
  chats: () => <SettingsScreen subpage="chats" />,
  connection: () => <SettingsScreen subpage="connection" />,
  voice: () => <SettingsScreen subpage="voice" />,
  automations: AutomationsSettings,
  models: ModelsSettings,
  storage: StorageSettings,
  cloud: CloudSyncScreen,
  'custom-dictionary': CustomDictionaryScreen,
  diagnostics: SettingsDiagnosticsScreen,
  support: SupportScreen,
  telegram: TelegramSettingsScreen,
}

// settings opened from the workspace: the shared dialog's large size over the
// current screen. its pages open inside it, keeping the address in step, and
// /settings loaded directly renders the full page instead.
export function SettingsDialog() {
  const router = useRouter()
  const [open, setOpen] = useState(true)
  const [page, setPage] = useState<string>()
  const afterClose = useRef<() => void>(undefined)
  const modelName = page?.startsWith('model/') ? page.slice('model/'.length) : undefined
  const Page = page ? PAGES[page] : undefined
  const control = {
    page,
    open(next?: string) {
      setPage(next)
      window.history.replaceState(window.history.state, '', next ? `/settings/${next}` : '/settings')
    },
    close(after?: () => void) {
      afterClose.current = after
      setOpen(false)
    },
  }
  return (
    <DialogSurface
      open={open}
      onOpenChange={setOpen}
      onOpenChangeComplete={(next) => {
        if (next) return
        const after = afterClose.current
        if (!closeIntercept()) router.replace('/')
        // the next route waits for the history step back off the dialog's entry
        if (after) window.addEventListener('popstate', after, { once: true })
      }}
      size="large"
      label="Settings"
    >
      <SettingsInDialog.Provider value={control}>
        {modelName ? <ModelSettings key={page} name={modelName} /> : Page ? <Page key={page} /> : <SettingsScreen />}
      </SettingsInDialog.Provider>
    </DialogSurface>
  )
}

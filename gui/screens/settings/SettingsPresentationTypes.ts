import type { ReactNode } from 'react'

export type SettingsChromeProps = {
  children: ReactNode
  detailTitle?: string
  // the page a detail page was opened from
  parent?: SettingsPaneId
  refresh?: () => void
  refreshing?: boolean
}

export type SettingsPaneId = 'window' | 'connection' | 'models' | 'chats' | 'voice' | 'shortcuts' | 'appearance' | 'about'

export type SettingsPaneProps = { id: SettingsPaneId; children: ReactNode }

export type SettingsSectionProps = {
  testID?: string
  title?: string
  footer?: string
  children: ReactNode
}

export type SettingsRowProps = { testID?: string; children: ReactNode }

export type SwitchRowProps = {
  testID?: string
  label: string
  checked: boolean
  disabled?: boolean
  error?: string
  onChange: (checked: boolean) => void
  // what the row says beside its switch, in place of the label alone
  children?: ReactNode
}

export type ChoiceRowProps = {
  testID?: string
  title: string
  subtitle?: string
  selected: boolean
  disabled?: boolean
  onPress: () => void
}

export type PreferenceChoicesProps = { label: string; options: ChoiceRowProps[] }

export type SplitAction = {
  testID?: string
  label: string
  onPress: () => void
  danger?: boolean
}

export type SplitRowProps = { left: SplitAction; right: SplitAction }

export type PressRowProps = SplitAction & {
  accent?: string
  disabled?: boolean
}

export type NavRowProps = {
  testID?: string
  title: string
  subtitle?: string
  value?: string
  leading?: ReactNode
  accent?: string
  onPress: () => void
}

export type InfoRowProps = { testID?: string; label: string; value: string; onPress?: () => void }

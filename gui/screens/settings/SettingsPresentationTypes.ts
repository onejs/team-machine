import type { ReactNode } from 'react'

export type SettingsChromeProps = {
  children: ReactNode
  detailTitle?: string
  refresh?: () => void
  refreshing?: boolean
}

export type SettingsPaneId = 'window' | 'connection' | 'chats' | 'voice' | 'shortcuts' | 'appearance' | 'about'

export type SettingsPaneProps = { id: SettingsPaneId; children: ReactNode }

export type SettingsSectionProps = {
  testID?: string
  title?: string
  footer?: string
  children: ReactNode
}

export type SettingsRowProps = { testID?: string; children: ReactNode }

export type ChoiceRowProps = {
  testID?: string
  title: string
  subtitle?: string
  selected: boolean
  disabled?: boolean
  onPress: () => void
}

export type PreferenceChoicesProps = { label: string; options: ChoiceRowProps[]; showLabel?: boolean }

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

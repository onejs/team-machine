import { One, systemColor } from 'one'

export * from './stageBodyColors'

export const textInputColors = (_scheme: 'light' | 'dark') =>
  One.platform === 'macos'
    ? { text: '-apple-system-text', placeholder: systemColor.placeholderText }
    : { text: 'var(--ab-text)', placeholder: 'var(--ab-text-dim)' }

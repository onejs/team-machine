import { appThemes } from '~/theme/themes'

export * from './stageBodyColors'


export const textInputColors = (scheme: 'light' | 'dark') => {
  const { color11, color9 } = appThemes[scheme]
  return { text: color11, placeholder: color9 }
}

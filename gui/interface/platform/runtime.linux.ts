export * from './stageBodyColors'


export const textInputColors = (scheme: 'light' | 'dark') =>
  scheme === 'dark'
    ? { text: '#e5e5e5', placeholder: '#737373' }
    : { text: '#212121', placeholder: '#6d6d6d' }

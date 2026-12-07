import { One, style } from 'one'

// inline-block on iOS splits a single PeachText paragraph into separate fragments
// whose measured flex height under-reports wrapped lines, overflowing user bubbles.
export const mentionLink = style(
  One.platform === 'ios'
    ? { textDecorationLine: 'underline' }
    : {
        display: 'inline-block',
        maxWidth: '100%',
        textDecorationLine: 'underline',
      },
)

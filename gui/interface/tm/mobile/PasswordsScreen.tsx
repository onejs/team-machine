import { style } from 'one'
import { column, fill, textSize } from '~/interface/layout'

const passwordsScreenColumn = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  padding: 'var(--c-space-6)',
})

const passwordsScreenText = style(textSize[4], { color: 'var(--color11)', textAlign: 'center' })

// passwords live only on the phone (PasswordsScreen.native.tsx).
export function PasswordsScreen() {
  return (
    <div {...passwordsScreenColumn}>
      <span {...passwordsScreenText}>
        Passwords are saved on your phone. Add them in the app's Settings there.
      </span>
    </div>
  )
}

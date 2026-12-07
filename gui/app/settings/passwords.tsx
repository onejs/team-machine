import { Stack } from 'one'
import { PasswordsScreen } from '~/interface/tm/mobile/PasswordsScreen'

export default function PasswordsRoute() {
  return (
    <>
      <Stack.Screen options={{ headerShown: true, headerBackButtonDisplayMode: 'minimal', title: 'Passwords' }} />
      <PasswordsScreen />
    </>
  )
}

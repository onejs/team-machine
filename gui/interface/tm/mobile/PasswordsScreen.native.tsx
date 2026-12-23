import { systemColor } from 'one'
import { iOS } from 'one/ios'
import { usePipHidden } from '../FloatingPip'
import { usePasswordSettings } from './usePasswordSettings'

const Swift = iOS

// passwords agents can ask for with `tm app secret <name>`. each one stays in this
// phone's keychain behind Face ID; approving a request seals it to the asking
// command alone.
export function PasswordsScreen() {
  usePipHidden(true)
  const { names, name, setName, password, setPassword, canSave, save, remove } =
    usePasswordSettings()
  return (
    <Swift.List testID="passwords-screen" listStyle="insetGrouped" style={{ flex: 1 }}>
      <Swift.Section
        title="Add"
        footer="Agents ask for a password by name with tm app secret <name>. You approve each request with Face ID."
      >
        <Swift.TextField testID="password-name" text={name} onTextChange={setName} prompt="Name, like studio-sudo" swiftStyle={PLAIN_FIELD} />
        <Swift.SecureField testID="password-value" text={password} onTextChange={setPassword} onSubmit={save} prompt="Password" />
        <Swift.Button testID="password-save" label="Save" onPress={save} swiftStyle={canSave ? undefined : DISABLED} />
      </Swift.Section>
      <Swift.Section title="Saved">
        {names.length === 0 ? (
          <Swift.Text text="No passwords yet" swiftStyle={{ foregroundStyle: systemColor.secondaryLabel }} />
        ) : (
          names.map((entry) => (
            <Swift.SwipeActions key={entry}>
              <Swift.Label label={entry} systemImage="key.fill" />
              <Swift.SwipeActions.Actions edge="trailing">
                <Swift.Button label="Delete" systemImage="trash" swiftStyle={{ tint: systemColor.systemRed }} onPress={() => remove(entry)} />
              </Swift.SwipeActions.Actions>
            </Swift.SwipeActions>
          ))
        )}
      </Swift.Section>
    </Swift.List>
  )
}

const DISABLED = { disabled: true } as const
const PLAIN_FIELD = { textInputAutocapitalization: 'never', autocorrectionDisabled: true } as const

import { Android } from 'one/android'
import { usePasswordSettings } from './usePasswordSettings'

const Native = Android
const fullWidth = { fillMaxWidth: true }

export function PasswordsScreen() {
  const { names, name, setName, password, setPassword, canSave, save, remove } =
    usePasswordSettings()
  return (
    <Native.LazyColumn
      testID="passwords-screen"
      style={{ flex: 1 }}
      contentPadding={{ start: 16, end: 16, top: 16, bottom: 16 }}
      verticalArrangement={{ spacedBy: 12 }}
    >
      <Native.Text text="Add" fontWeight="semiBold" />
      <Native.TextField
        testID="password-name"
        text={name}
        onTextChange={setName}
        label="Name"
        placeholder="studio-sudo"
        capitalization="none"
        autoCorrect={false}
        composeStyle={fullWidth}
      />
      <Native.TextField
        testID="password-value"
        text={password}
        onTextChange={setPassword}
        label="Password"
        keyboardType="password"
        secureText
        imeAction="done"
        onSubmit={save}
        composeStyle={fullWidth}
      />
      <Native.Button testID="password-save" label="Save" disabled={!canSave} onPress={save} />
      <Native.Text text="Saved" fontWeight="semiBold" />
      {names.length ? (
        names.map((entry) => (
          <Native.ListItem key={entry}>
            <Native.ListItem.HeadlineContent>
              <Native.Text text={entry} />
            </Native.ListItem.HeadlineContent>
            <Native.ListItem.TrailingContent>
              <Native.Button
                label="Delete"
                accessibilityLabel={'Delete ' + entry}
                variant="text"
                tone="danger"
                onPress={() => remove(entry)}
              />
            </Native.ListItem.TrailingContent>
          </Native.ListItem>
        ))
      ) : (
        <Native.Text text="No passwords yet" />
      )}
    </Native.LazyColumn>
  )
}

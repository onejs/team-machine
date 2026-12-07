import { Stack, systemColor } from 'one'
import { iOS } from 'one/ios'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { useCustomDictionary } from '~/interface/tm/mobile/useCustomDictionary'

const Swift = iOS

// the words dictation favors, as a native settings list like passwords: type a
// word and return or Add, swipe a word to delete it.
export function CustomDictionaryScreen() {
  usePipHidden(true)
  const { words, draft, setDraft, canAdd, add, remove } = useCustomDictionary()
  return (
    <>
      <Stack.Screen options={{ headerShown: true, headerBackButtonDisplayMode: 'minimal', title: 'Custom Words' }} />
      <Swift.List testID="custom-dictionary-screen" listStyle="insetGrouped" style={{ flex: 1 }}>
        <Swift.Section title="Add" footer="Dictation prefers these spellings for names, commands and jargon.">
          <Swift.TextField
            testID="settings-custom-dictionary-input"
            text={draft}
            onTextChange={setDraft}
            onSubmit={() => void add()}
            prompt="Word or phrase"
            swiftStyle={PLAIN_FIELD}
          />
          <Swift.Button
            testID="settings-custom-dictionary-add"
            label="Add"
            onPress={() => void add()}
            swiftStyle={canAdd ? undefined : DISABLED}
          />
        </Swift.Section>
        <Swift.Section title="Words">
          {words.length === 0 ? (
            <Swift.Text
              testID="settings-custom-dictionary-empty"
              text="No custom words yet"
              swiftStyle={{ foregroundStyle: systemColor.secondaryLabel }}
            />
          ) : (
            words.map((word) => (
              <Swift.SwipeActions key={word}>
                <Swift.Text testID={`settings-custom-dictionary-row:${word}`} text={word} />
                <Swift.SwipeActions.Actions edge="trailing">
                  <Swift.Button label="Delete" systemImage="trash" buttonRole="destructive" onPress={() => void remove(word)} />
                </Swift.SwipeActions.Actions>
              </Swift.SwipeActions>
            ))
          )}
        </Swift.Section>
      </Swift.List>
    </>
  )
}

const DISABLED = { disabled: true } as const
const PLAIN_FIELD = { textInputAutocapitalization: 'never', autocorrectionDisabled: true, submitLabel: 'done' } as const

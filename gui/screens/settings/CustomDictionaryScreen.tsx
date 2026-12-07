import { HapticTap, style, systemColor } from 'one'
import * as UI from 'one/ui'
import { macOS } from 'one/macos'
import { Plus } from '~/interface/icons/lucide'
import { SettingsScreenChrome, isMacSettings } from './SettingsScreenChrome'
import { Section } from './SettingsScreenRows'
import { useCustomDictionary } from '~/interface/tm/mobile/useCustomDictionary'
import { column, fill, lines, row, textSize } from '~/interface/layout'

const addWordButton = style(row, {
  width: 42, height: 42, borderRadius: 999, alignItems: 'center', justifyContent: 'center',
  backgroundColor: 'var(--color4)', opacity: { active: 0.85 },
})
const addWordButtonReady = style(addWordButton, { backgroundColor: 'var(--accent9)' })

const customDictionaryScreen = style(column, fill, { backgroundColor: isMacSettings ? 'transparent' : 'var(--color1)' })

const dictionarySection = style(column, { gap: 'var(--c-space-2)' })

const dictionarySectionTitle = style(textSize[2], {
  color: 'var(--color9)',
  fontWeight: '700',
  paddingLeft: 'var(--c-space-2)',
  paddingRight: 'var(--c-space-2)',
  letterSpacing: 0,
})

const dictionaryWordList = style(column, {
  backgroundColor: 'var(--color2)',
  borderRadius: 'var(--c-radius-8)',
  overflow: 'hidden',
})

const customDictionaryEditorRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: isMacSettings ? '10px 14px' : 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: isMacSettings ? 44 : 58,
})

const customDictionaryEditorBox = style(column, {
  height: isMacSettings ? 0.5 : 'var(--hairline)',
  marginLeft: isMacSettings ? 14 : 'var(--c-space-3-5)',
  marginRight: isMacSettings ? 14 : 0,
  backgroundColor: isMacSettings ? 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.09))' : 'var(--color5)',
  opacity: isMacSettings ? 1 : 0.7,
})

const settingsCustomDictionaryEmpty = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  padding: isMacSettings ? '10px 14px' : 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: isMacSettings ? 42 : 56,
})

const customDictionaryEditorText = style(textSize[4], fill, {
  color: isMacSettings ? systemColor.secondaryLabel : 'var(--color9)',
  ...(isMacSettings ? { fontSize: 13 } : {}),
})

const dictionaryInput = style(fill, {
  '--tm-field-placeholder': isMacSettings ? systemColor.tertiaryLabel : 'var(--color8)',
  minWidth: 0,
  boxSizing: 'border-box',
  margin: 0,
  padding: isMacSettings ? '6px 10px' : '10px 12px',
  borderWidth: isMacSettings ? 0.5 : 'var(--hairline)',
  borderStyle: 'solid',
  borderColor: isMacSettings ? 'light-dark(rgba(0, 0, 0, 0.14), rgba(255, 255, 255, 0.16))' : 'var(--color6)',
  borderRadius: isMacSettings ? 7 : 10,
  outlineStyle: 'none',
  backgroundColor: isMacSettings ? 'light-dark(rgba(255, 255, 255, 0.75), rgba(255, 255, 255, 0.06))' : 'var(--color3)',
  fontFamily: 'var(--f-family)',
  fontSize: isMacSettings ? 13 : 16,
  fontWeight: isMacSettings ? '400' : '500',
  color: isMacSettings ? systemColor.label : 'var(--color12)',
})

const dictionaryWord = style(textSize[5], lines[2], fill, {
  fontWeight: isMacSettings ? '500' : '600',
  color: isMacSettings ? systemColor.label : 'var(--color12)',
  ...(isMacSettings ? { fontSize: 13 } : {}),
})

const dictionaryWordRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  padding: isMacSettings ? '8px 14px' : 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: isMacSettings ? 38 : 52,
  backgroundColor: isMacSettings ? 'transparent' : 'var(--color2)',
})

export function CustomDictionaryScreen() {
  const dictionary = useCustomDictionary()
  return (
    <div {...customDictionaryScreen} data-testid="custom-dictionary-screen">
      <SettingsScreenChrome detailTitle="Custom words">
        {isMacSettings ? (
          <Section
            title="Custom words"
            footer="Words added here bias speech-to-text recognition toward your project names, commands, and acronyms."
          >
            <CustomDictionaryEditor {...dictionary} />
          </Section>
        ) : (
          <div {...dictionarySection}>
            <span {...dictionarySectionTitle}>
              Custom words
            </span>
            <div {...dictionaryWordList}>
              <CustomDictionaryEditor {...dictionary} />
            </div>
          </div>
        )}
      </SettingsScreenChrome>
    </div>
  )
}

function CustomDictionaryEditor({ words, draft, setDraft, canAdd, add, remove }: ReturnType<typeof useCustomDictionary>) {
  return (
    <div {...column}>
      <div {...customDictionaryEditorRow}>
        <input
          {...dictionaryInput}
          className={`${dictionaryInput.className} tm-field`}
          data-testid="settings-custom-dictionary-input"
          value={draft}
          onChange={(event) => setDraft(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter') void add()
          }}
          enterKeyHint="done"
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          placeholder="Add word or phrase"
        />
        {isMacSettings ? (
          <macOS.Button
            title="Add"
            prominent={canAdd}
            disabled={!canAdd}
            testID="settings-custom-dictionary-add"
            onPress={() => { if (canAdd) void add() }}
            style={{ width: 64, height: 24 }}
          />
        ) : (
          <UI.Button
            {...(canAdd ? addWordButtonReady : addWordButton)}
            data-testid="settings-custom-dictionary-add"
            disabled={!canAdd}
            onClick={canAdd ? add : undefined}
            aria-label="Add custom dictionary word"
            aria-disabled={!canAdd}
          >
            <Plus size={19} color={`${canAdd ? "accent12" : "color9"}`} />
          </UI.Button>
        )}
      </div>

      <div {...customDictionaryEditorBox} />

      {words.length ? (
        words.map((word, index) => (
          <div {...column} key={word}>
            {index > 0 ? (
              <div {...customDictionaryEditorBox} />
            ) : null}
            <DictionaryWordRow word={word} onDelete={() => remove(word)} />
          </div>
        ))
      ) : (
        <div {...settingsCustomDictionaryEmpty} data-testid="settings-custom-dictionary-empty">
          <span {...customDictionaryEditorText}>
            No custom words yet
          </span>
        </div>
      )}
    </div>
  )
}

// uikit's own trailing swipe action, as in a settings list: swipe to bare Delete,
// tap it to remove.
function DictionaryWordRow({ word, onDelete }: { word: string; onDelete: () => void }) {
  return (
    <UI.Swipeable.Root>
      <UI.Swipeable.Actions edge="trailing" fullSwipe={false}>
        <UI.Swipeable.Action destructive onAction={onDelete}>
          Delete
        </UI.Swipeable.Action>
      </UI.Swipeable.Actions>
      <HapticTap {...dictionaryWordRow} data-testid={`settings-custom-dictionary-row:${word}`}>
        <span {...dictionaryWord}>{word}</span>
      </HapticTap>
    </UI.Swipeable.Root>
  )
}

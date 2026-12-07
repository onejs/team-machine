import { systemColor } from 'one'
import { iOS } from 'one/ios'
import type { ReleaseNote } from '~/interface/platform/ota-whats-new'
import { NativeFormSheet } from '../NativeFormSheet.ios'

const Swift = iOS

function releaseLabel(note: ReleaseNote): string {
  const version = note.appVersion ? `Version ${note.appVersion}` : 'Update'
  const when = new Date(note.publishedAt).toLocaleDateString(undefined, { month: 'short', day: 'numeric' })
  const sha = note.gitCommit.slice(0, 7)
  return [version, when === 'Invalid Date' ? '' : when, sha].filter(Boolean).join(', ')
}

// the "What's New" sheet shown after an OTA applies, and again from Changelog.
export function OtaWhatsNewSheet({ notes, onClose }: { notes: readonly ReleaseNote[] | null; onClose: () => void }) {
  return (
    <NativeFormSheet
      open={!!notes && notes.length > 0}
      onOpenChange={(next) => {
        if (!next) onClose()
      }}
      title="What's New"
      dismiss="done"
      closeTestID="ota-whats-new-done"
    >
      <Swift.List testID="ota-whats-new-sheet" listStyle="insetGrouped" style={{ flex: 1 }}>
        {(notes ?? []).map((note) => (
          <Swift.Section key={note.gitCommit} title={releaseLabel(note)}>
            {note.commits.length === 0 ? (
              <Swift.Text
                text="Internal improvements and fixes."
                swiftStyle={{ foregroundStyle: systemColor.secondaryLabel }}
              />
            ) : (
              note.commits.map((commit) => <Swift.Text key={commit.sha} text={commit.subject} />)
            )}
          </Swift.Section>
        ))}
      </Swift.List>
    </NativeFormSheet>
  )
}

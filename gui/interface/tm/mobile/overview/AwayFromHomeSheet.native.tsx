import { systemColor } from 'one'
import { iOS } from 'one/ios'
import { memo } from 'react'
import { NativeFormSheet } from '../../NativeFormSheet.ios'
import { openExternalUrl } from '~/interface/platform/siteActions'
import { uiState } from '../../uiState'

const Swift = iOS

const TAILSCALE_APP_STORE_URL = 'https://apps.apple.com/app/tailscale/id1470499037'

const offered = uiState<boolean>('awayFromHomeOffered', false, (stored): stored is boolean => typeof stored === 'boolean')
export const awayFromHomeOffered = offered.get
export const markAwayFromHomeOffered = () => offered.set(true)

// shown once, after the first pairing that reached the Mac over the home network.
export const AwayFromHomeSheet = memo(function AwayFromHomeSheet({
  open,
  onClose,
  onSetUpCloudSync,
}: {
  open: boolean
  onClose: () => void
  onSetUpCloudSync: () => void
}) {
  return (
    <NativeFormSheet
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose()
      }}
      title="Use Away from Home"
      dismiss="done"
      closeTestID="away-from-home-close"
    >
      <Swift.List testID="away-from-home-sheet" listStyle="insetGrouped" style={{ flex: 1 }}>
        <Swift.Section>
          <Swift.Text
            text="This iPhone reaches your Mac over your home network. Pick one way to keep it connected when you leave."
            swiftStyle={LEAD}
          />
        </Swift.Section>

        <Swift.Section title="Tailscale">
          <Swift.VStack alignment="leading" spacing={6}>
            <Swift.Label label="Private network" systemImage="network" swiftStyle={TITLE} />
            <Swift.Text
              text="Install Tailscale on this iPhone and your Mac, signed in to the same account. Team Machine then reaches your Mac directly from anywhere."
              swiftStyle={DETAIL}
            />
          </Swift.VStack>
          <Swift.Button
            testID="away-from-home-tailscale"
            label="Get Tailscale"
            systemImage="arrow.up.forward.app"
            onPress={() => void openExternalUrl(TAILSCALE_APP_STORE_URL)}
          />
        </Swift.Section>

        <Swift.Section title="Cloud sync">
          <Swift.VStack alignment="leading" spacing={6}>
            <Swift.Label label="End-to-end encrypted" systemImage="lock.icloud" swiftStyle={TITLE} />
            <Swift.Text
              text="Your session list stays current anywhere. Terminals, files and diffs still come straight from your Mac and never pass through the cloud."
              swiftStyle={DETAIL}
            />
          </Swift.VStack>
          <Swift.Button
            testID="away-from-home-cloud"
            label="Set Up Cloud Sync"
            systemImage="chevron.right"
            onPress={onSetUpCloudSync}
          />
        </Swift.Section>
      </Swift.List>
    </NativeFormSheet>
  )
})

const LEAD = { fontSize: 15, foregroundStyle: systemColor.secondaryLabel } as const
const TITLE = { fontSize: 17, fontWeight: 'semibold', foregroundStyle: systemColor.label } as const
const DETAIL = { fontSize: 15, foregroundStyle: systemColor.secondaryLabel } as const

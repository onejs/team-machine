import { FeedProvider } from '~/features/tm/feed/useFeed'
import { ShareAutoPipBridge as NativeShareAutoPipBridge } from './ShareAutoPipBridge.native'

// the native bridge reads the feed, which only the ios root layout provides; the
// One macOS ControlRoom mounts this under its own TeamMachineProvider, so the feed goes here
export function ShareAutoPipBridge() {
  return (
    <FeedProvider>
      <NativeShareAutoPipBridge />
    </FeedProvider>
  )
}

import { observeMutation as observeZeroMutation } from 'limesync/data'
import { flushPendingWakes } from './scrollUpdates'

export function observeMutation(
  ...args: Parameters<typeof observeZeroMutation>
): ReturnType<typeof observeZeroMutation> {
  flushPendingWakes()
  const [mutation] = args
  const done = observeZeroMutation(...args)
  // flush on optimistic client settlement so local taps paint immediately
  // without waiting for the server round-trip or roster wake timer.
  if (mutation && typeof mutation === 'object' && 'client' in mutation) {
    void Promise.resolve(mutation.client).then(
      () => flushPendingWakes(),
      () => flushPendingWakes(),
    )
  }
  void Promise.resolve(done).finally(() => flushPendingWakes())
  return done
}

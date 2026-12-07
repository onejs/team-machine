import { setTimeout } from 'node:timers/promises'

/**
 * Run a supervised sidecar bridge to settle, then guarantee the process
 * exits. A bridge that returns or throws while client handles dangle
 * (Telegram long-polls, Zero sockets) would otherwise keep polling with no
 * owner watch: the messenger's 1s ppid interval is cleared in its finally,
 * so nothing ever stops it, and it conflicts with its replacement. The
 * unref'd timer only fires when handles dangle — a clean settle exits
 * immediately — and the Rust supervisor restarts us on a nonzero code.
 *
 * Lives apart from service-runtime.ts so its test child imports this one
 * file instead of both bridges' ~700-module graph: on a loaded host that
 * graph alone took seconds and starved the test's 8s exit deadline.
 */
export async function settleServiceRuntime(main: () => Promise<unknown>): Promise<void> {
  try {
    await main()
  } catch (error) {
    console.error(error instanceof Error ? (error.stack ?? error.message) : String(error))
    if (!process.exitCode) process.exitCode = 1
  } finally {
    // 1s grace lets piped stderr flush; then force the exit. Unref'd so a
    // clean settle (empty loop) exits without waiting.
    void setTimeout(1000, undefined, { ref: false }).then(() =>
      process.exit(process.exitCode ?? 0)
    )
  }
}

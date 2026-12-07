import { createZeroClientTransport } from 'limesync/client'
import { resolveDaemonQueryAst } from './daemonQueryTransform'
import { observeSyncPulls } from './syncHistory'

// A dev loop that swaps modules in place can evaluate this module
// a second time. orez keeps HTTP pull transports in a page-lifetime registry and
// its install guard compares queryTransform by IDENTITY, so a second evaluation
// mints a second closure and the next install throws "HTTP pull transport for
// http://127.0.0.1:7777/zero is already installed with different queryTransform"
// a minute into the session. Pinning the plugin to the page makes a re-evaluation
// reuse the first one, which is what the registry already assumes.
const DAEMON_ZERO_TRANSPORT = Symbol.for('team-machine.zero.daemonTransport')
const installedDaemonZeroTransport = Reflect.get(globalThis, DAEMON_ZERO_TRANSPORT) as
  | ReturnType<typeof createDaemonTransport>
  | undefined
function createDaemonTransport() {
  const plugin = createZeroClientTransport({
    // the daemon already exposes orez's notification-only /wake socket. keep the
    // five-minute pull as a safety floor, while daemon-side share/inbox writes
    // trigger an immediate pull through wake instead of accumulating until it.
    pullIntervalMs: 5 * 60_000,
    wake: true,
    queryTransform(name, args) {
      return resolveDaemonQueryAst(name, args)
    },
  })
  return {
    ...plugin,
    install(origin: string) {
      const transport = plugin.install(origin)
      observeSyncPulls(origin, transport)
      return transport
    },
  }
}
export const daemonZeroTransport = installedDaemonZeroTransport ?? createDaemonTransport()
if (!installedDaemonZeroTransport) {
  Reflect.set(globalThis, DAEMON_ZERO_TRANSPORT, daemonZeroTransport)
}

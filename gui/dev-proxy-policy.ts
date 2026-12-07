// Routes the DEV web server reverse-proxies to the daemon (TM_URL).
// `changeOrigin` stays false on every route so the daemon's same-origin
// CSRF/DNS-rebinding gate sees the browser's own Host and Origin together:
// rewriting Host to the upstream (changeOrigin: true) turns every
// offset-port page (4280 + PORT_OFFSET) into a cross-origin request the
// daemon must reject. Preserving Host never promotes a hostile Origin — a
// foreign Origin still mismatches Host and is rejected — and Origin itself
// is always forwarded untouched. Upstream selection stays purely by target
// (TM_URL, still configurable including other hostnames): the daemon does no
// hostname routing, so the preserved Host changes nothing downstream.
export const DEV_WEBSOCKET_PROXY_PATHS = new Set(['/zero', '/ws', '/server-tunnel'])

export const DEV_PROXY_PATHS = [
  '/api',
  '/zero',
  '/ws',
  '/server-tunnel',
]

export function devProxyTarget(): string {
  return process.env.TM_URL || 'http://127.0.0.1:7777'
}

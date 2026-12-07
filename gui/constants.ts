// brand
export const APP_NAME = 'Team Machine'

// the daemon this GUI is a client of. web dev points at a local `tm serve`;
// native/desktop override via env. no data layer here yet — the app is a thin
// client over REST/WS and will be entirely distributed.
export const TEAM_MACHINE_URL =
  (typeof process !== 'undefined' && process.env?.TM_URL) ||
  'http://127.0.0.1:7777'

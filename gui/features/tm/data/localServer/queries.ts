import { zql } from '../queryBuilder'

// passively-detected local dev servers (machine-wide scan), projected each
// reconcile tick by the daemon. Replaces GET /api/local-servers polling — used
// in the right pane's local-servers list. Lowest port first for a stable order.
export const localServers = () => zql.local_server.orderBy('port', 'asc').limit(100)

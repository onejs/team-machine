import { zql } from '../queryBuilder'

// active sites (dev servers exposed via `tm share <port>`). Replaces GET
// /api/sites polling — used in the right pane's sites list.
export const sites = () => zql.site.orderBy('created_at_ms', 'desc').limit(200)

export const sitesBySession = (props: { session_id: string }) =>
  zql.site.where('session_id', props.session_id).orderBy('created_at_ms', 'desc').limit(100)

import { zql } from '../queryBuilder'

// Support-table read used only by the supervised headless fleet interface.
// The public app never renders source cursors.
export const fleetSourceCursors = () => zql.cloud_source_cursor.orderBy('source_id', 'asc').limit(128)

import { markSingularQuery, zql } from '../queryBuilder'

// the chat view never needs a session's entire history at once — a long worker
// session has thousands of messages, and syncing them all is what made big
// sessions hang on open. Window to the most recent `limit` rows:
// orderBy('seq','desc') + limit gets the latest N, and the store reverses them
// back to ascending for display. The window GROWS on scroll-up: the store bumps
// `limit` by a page each time the user reaches the top (see SessionFeed's
// onStartReached), capped at the daemon's per-session mirror window, past which
// there's nothing more in Zero. Default keeps the first paint instant.
// NOT exported: every export of a query module is collected as a query fn
// (groupedQueries), so a bare const would break that contract.
const MESSAGE_WINDOW = 200

// session timeline — replaces GET /api/sessions/:id/timeline polling. `limit`
// is the live window size the store grows on scroll-up; omit for the default.
export const messagesBySession = (props: { session_id: string; limit?: number }) =>
  zql.message
    .where('session_id', props.session_id)
    .orderBy('seq', 'desc')
    .orderBy('ts_ms', 'desc')
    .orderBy('id', 'asc')
    .limit(props.limit ?? MESSAGE_WINDOW)

export const messageById = (props: { id: string }) => zql.message.where('id', props.id).one()
markSingularQuery(messageById)

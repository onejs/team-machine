import { markSingularQuery, zql } from '../queryBuilder'
// Unread shares and unresolved alerts outlive the inbox cap. A query limit
// would silently hide one of them after enough alerts accumulate.
export const allInboxItems = () => zql.inbox_item.orderBy('last_repeat_ms', 'desc')

// legacy unbounded feed read kept for compatibility with older query callers.
export const inboxItemsByKinds = (props: { kinds: string[] }) =>
  zql.inbox_item.where('kind', 'IN', props.kinds).orderBy('last_repeat_ms', 'desc')

// the feed's recent rows of some kinds. the kinds and the window are arguments
// so a change to either moves the query's hash and its materialization.
export const recentInboxItemsByKinds = (props: { kinds: string[]; limit: number }) =>
  zql.inbox_item.where('kind', 'IN', props.kinds).orderBy('last_repeat_ms', 'desc').limit(props.limit)

// what still asks for the user past the recent window.
export const unreadInboxItems = (props: { kinds: string[]; limit: number }) =>
  zql.inbox_item
    .where('kind', 'IN', props.kinds)
    .where('read_at_ms', 'IS', null)
    .orderBy('last_repeat_ms', 'desc')
    .limit(props.limit)

// every row of the sessions and items a feed surface holds open (a saved card,
// an opened agent card, a chat's own feed), however old.
export const inboxItemsForFeedFocus = (props: {
  kinds: string[]
  session_ids: string[]
  item_ids: string[]
  include_sessionless?: boolean
}) =>
  zql.inbox_item
    .where('kind', 'IN', props.kinds)
    .where(({ cmp, or }) => or(
      cmp('session_id', 'IN', props.session_ids),
      cmp('item_id', 'IN', props.item_ids),
      ...(props.include_sessionless ? [cmp('session_id', 'IS', null)] : []),
    ))
    .orderBy('last_repeat_ms', 'desc')

export const inboxItemById = (props: { id: string }) => zql.inbox_item.where('item_id', props.id).one()
markSingularQuery(inboxItemById)

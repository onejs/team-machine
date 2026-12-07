import { zql } from '../queryBuilder'

// Explicit shares created by `tm share`. File/folder bytes are fetched
// from the daemon only when opened.
//
// The window is sized against what the fleet actually makes, not a round
// number: measured 2026-09-15, the four machines hold 4,443 share rows and add
// ~586 a day, so the old 200 covered under eleven hours. Nothing on the Share
// screen says the list is truncated and there is no way to page past it, so a
// share from yesterday morning was simply not on the phone.
//
// The window is an ARGUMENT, and it has to stay one. A named query is
// identified by `hashOfNameAndArgs(name, args)` — its body is not hashed at
// all. So when this limit lived in the body and was raised 200 -> 2000, the
// hash did not move, every client group kept the result set it had already
// materialized under that hash, and new shares stopped arriving on the phone
// entirely. Measured in zero.sqlite the same day: hash 3m3z2l98c8aq1 held two
// ASTs differing only in `limit`, eight client groups pinned at exactly 200
// rows whose newest share was from the previous day, and the two groups that
// did get 2000 were frozen too. That is the "why is the share not coming to
// me" and the "no pip window opens sometimes" report. Anything tunable in one
// of these queries belongs in props, where the hash can see it.
export const SHARE_WINDOW = 2_000
export const shares = (props: { limit: number }) =>
  zql.share_item.orderBy('created_at_ms', 'desc').limit(props.limit)

// A session's share history for viewers and the attachments menu. The chat
// timeline gets its inline shares through messagesBySession.
export const sharesBySession = (props: { session_id: string }) =>
  zql.share_item.where('session_id', props.session_id).orderBy('created_at_ms', 'desc').limit(1_000)

// link shares, which a session's preview button opens. they are rare, so the
// window holds every recent one without the file and folder history.
export const urlShares = (props: { limit: number }) =>
  zql.share_item.where('kind', 'url').orderBy('created_at_ms', 'desc').limit(props.limit)

// exact metadata for attachment references carried by inbox items. Callers pass
// only the ids needed by the selected thread, and each item carries at most
// four images plus one primary share. This avoids the global recents window
// dropping an older thread's content.
export const sharesByIds = (props: { share_ids: string[] }) =>
  zql.share_item
    .where('share_id', 'IN', props.share_ids)
    .orderBy('created_at_ms', 'desc')
    .limit(5_000)

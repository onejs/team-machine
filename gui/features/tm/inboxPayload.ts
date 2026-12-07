// Kind-specific extras on an `inbox_item`. The columns every kind needs
// (title, body, thread, read state) are real columns; only what varies by kind
// lives here, so a query can filter and sort without unpacking JSON.
//
// The daemon writes this from `src/inbox.rs`; keep the two shapes in step.

/// One option on a `question` item. Answering resolves through the session's
/// existing pending-question machinery (`src/answer.rs`), so `label` has to be
/// exactly the label that machinery matches on.
export type InboxQuestionOption = {
  readonly label: string
}

/// An image attached to an `update`. The bytes stay in the attachment lane that
/// already serves shares; the app prefetches them when the row syncs so the
/// item reads offline. Only the reference is replicated.
export type InboxImageRef = {
  readonly share_id: string
  readonly mime_type?: string
}

export type InboxPayload = {
  /// `share` items: what to open, mirroring the share_item columns so the row
  /// renders without a join.
  readonly share_id?: string
  readonly share_kind?: 'File' | 'Folder' | 'Url' | 'Session'
  /// SHA-256 hex digest of a shared file's bytes, used to guard structured answers.
  readonly share_digest?: string
  /// on an update, true identifies a delivered final reply. its replace_key
  /// carries the original timeline id and, for long updates, the part number.
  readonly auto_open?: boolean
  readonly url?: string
  readonly path?: string
  readonly mime_type?: string
  /// `question` items: the options rendered as inline pills on the list row.
  /// Absent or empty means a free-text question, which replies through the chat.
  readonly options?: readonly InboxQuestionOption[]
  /// `update` items: images to prefetch and render inline.
  readonly images?: readonly InboxImageRef[]
  /// `update --key`: the stable key whose prior item this one replaced. Kept so
  /// a status-board item can be traced back across replacements.
  readonly replace_key?: string
  /// `question` items: whether a caller is still parked waiting on the answer.
  /// `tm session inbox ask --no-wait` and a wait that timed out write `false`; absent means
  /// yes, which is what an ordinary `tm session inbox ask` writes. A question nobody is
  /// waiting on stops pinning itself above the fold.
  readonly awaiting_answer?: boolean
  /// `tm app secret <name>` questions: the phone answers with the named password
  /// sealed to this one-time base64url X25519 key (features/tm/secrets).
  readonly secret_request?: { readonly name: string; readonly public_key: string }
}

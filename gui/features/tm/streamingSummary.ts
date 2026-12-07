// the producer half: a summary_chunk frame straight onto the card that wants it.
//
// the daemon pushes each summary chunk over the WS channel and separately
// writes it to the session's latest_summary_* columns. the WS frame lands
// first, so between the two there is a window where a card still shows the
// PREVIOUS summary even though the new one is already in the browser. this
// closes that window.
//
// it is also the reason the value is worth routing per session rather than into
// the shared view model: a chunk for one session can only wake the cards that
// asked for that session, instead of every mounted card re-deriving.
//
// display only. nothing here writes a Zero row, and the overlay hands off the
// moment the daemon's durable write arrives, so a reader that misses every
// frame still ends up on the committed summary.

import { createLocalRealtime } from 'limesync/realtime'
import type { ApiSummaryChunk } from './api'
import { randomID } from './encryption/random'
import { streaming } from './streamingFields'

// The producer is the tab that received the frame and the subscribers are the
// components in that same tab, so there is nothing to send over a network and
// nobody to authorize: a single-client realtime is the whole host.
export const realtime = createLocalRealtime({
  manifest: streaming.manifest,
  // orez defaults generation ids to crypto.randomUUID(), which the desktop JS context does not
  // have, so on device every publish threw here and the card never saw a chunk.
  randomID,
  onError: (message) => {
    console.error(`[streaming] ${message}`)
  },
})

// A chunk carries a whole summary, so this replaces rather than extends. Both
// fields are declared mode:'replace' for exactly that reason.
export function publishSummaryChunk(
  sessionId: string,
  chunk: ApiSummaryChunk,
  body: string,
): void {
  if (body) {
    realtime.fields.set(streaming.session.latest_summary_body({ id: sessionId }), body)
  }
  const headline = chunk.delta_title || chunk.headline
  if (headline) {
    realtime.fields.set(
      streaming.session.latest_summary_headline({ id: sessionId }),
      headline,
    )
  }
}


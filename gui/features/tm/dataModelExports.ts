import {
  MAX_TIMELINE_ENTRIES,
  appendTimelineEntries,
  condenseToolArgs,
  liveOverlayActivityForTimeline,
  mergeActivity,
  mergeSelectedMessageTimelineWindow,
  messageRowsToTimelineEntries,
  summaryActivity,
  summaryChunkMarkdown,
  summaryMessages,
  timelineToActivity,
  wsFrameToTimelineEntry,
} from '../session/timelineModel'
import {
  isBenignZeroTransportError,
  isZeroMutationSchemaDriftError,
  isZeroClientStateLostError,
} from '../session/sendModel'
import {
  deepEqual,
  flatSession,
  stablePayload,
  titleForSession,
} from './storeModel'
import { normalizeSelectedSessionId } from './storeRuntime'
import { applyFrames } from './wsModel'

export const __teamMachineDataModel = {
  MAX_TIMELINE_ENTRIES,
  appendTimelineEntries,
  applyFrames,
  condenseToolArgs,
  deepEqual,
  liveOverlayActivityForTimeline,
  messageRowsToTimelineEntries,
  mergeSelectedMessageTimelineWindow,
  mergeActivity,
  isBenignZeroTransportError,
  isZeroMutationSchemaDriftError,
  isZeroClientStateLostError,
  normalizeSelectedSessionId,
  flatSession,
  stablePayload,
  summaryActivity,
  summaryChunkMarkdown,
  summaryMessages,
  timelineToActivity,
  titleForSession,
  wsFrameToTimelineEntry,
}

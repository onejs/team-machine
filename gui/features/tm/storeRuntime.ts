import type { ApiWsEvent } from "./api";
import type { TeamMachineViewModel } from "./types";

export const EMPTY_MODEL: TeamMachineViewModel = {
  timelineBySession: {},
  timelineNextSeqBySession: {},
  conversationReplayCursorBySession: {},
  messagesBySession: {},
  sessionContextLoadedBySession: {},
  zeroConversationLoadedBySession: {},
  activityBySession: {},
  streamingBySession: {},
  turnEndBySession: {},
  changedFilesBySession: {},
  changedFilesByTree: {},
  changedFilesLoadedByTree: {},
  sessionGitActivityBySession: {},
};

export function closeWsAfterOpen(ws: WebSocket | null) {
  if (!ws) return;
  if (ws.readyState === WebSocket.CONNECTING) {
    ws.onopen = () => ws.close();
    ws.onerror = null;
    ws.onmessage = null;
    return;
  }
  ws.close();
}

export function removeActiveSession(model: TeamMachineViewModel, sessionId: string) {
  const next = cloneModel(model);
  delete next.timelineBySession[sessionId];
  delete next.timelineNextSeqBySession[sessionId];
  delete next.conversationReplayCursorBySession[sessionId];
  delete next.messagesBySession[sessionId];
  delete next.sessionContextLoadedBySession[sessionId];
  delete next.zeroConversationLoadedBySession[sessionId];
  delete next.activityBySession[sessionId];
  delete next.turnEndBySession[sessionId];
  delete next.streamingBySession[sessionId];
  delete next.changedFilesBySession[sessionId];
  delete next.sessionGitActivityBySession[sessionId];
  return next;
}

const PRUNABLE_SESSION_MAPS = [
  "timelineBySession",
  "timelineNextSeqBySession",
  "conversationReplayCursorBySession",
  "messagesBySession",
  "sessionContextLoadedBySession",
  "zeroConversationLoadedBySession",
  "activityBySession",
  "changedFilesBySession",
  "sessionGitActivityBySession",
] as const;

// keeps per-session transcript/summary/diff maps bounded across long browsing
// sessions without evicting recently visited, actively streaming, or live-terminal chats.
export function pruneInactiveSessions(
  model: TeamMachineViewModel,
  keepIds: ReadonlySet<string>,
  maxSessions = 16,
): TeamMachineViewModel {
  const seen = new Set<string>();
  for (const key of PRUNABLE_SESSION_MAPS) {
    const map = model[key];
    for (const id in map) seen.add(id);
  }
  if (seen.size <= maxSessions) return model;
  const evict: string[] = [];
  for (const id of seen) {
    if (keepIds.has(id) || model.streamingBySession[id]) continue;
    evict.push(id);
  }
  if (!evict.length) return model;
  const next = cloneModel(model);
  for (const id of evict) {
    for (const key of PRUNABLE_SESSION_MAPS) {
      delete next[key][id];
    }
  }
  return next;
}

export function dropSessionDraft(model: TeamMachineViewModel, sessionId: string) {
  if (!model.streamingBySession[sessionId]) return model;
  const streamingBySession = { ...model.streamingBySession };
  delete streamingBySession[sessionId];
  return { ...model, streamingBySession };
}

export function dropPendingSessionDrafts(frames: ApiWsEvent[], sessionId: string) {
  return frames.filter((frame) => !(
    frame.type === "activity.assistant_message" && frame.is_streaming && frame.session_id === sessionId
  ));
}

export function cloneModel(model: TeamMachineViewModel): TeamMachineViewModel {
  return {
    ...EMPTY_MODEL,
    ...model,
    timelineBySession: { ...model.timelineBySession },
    timelineNextSeqBySession: { ...model.timelineNextSeqBySession },
    conversationReplayCursorBySession: { ...model.conversationReplayCursorBySession },
    messagesBySession: { ...model.messagesBySession },
    sessionContextLoadedBySession: { ...model.sessionContextLoadedBySession },
    zeroConversationLoadedBySession: { ...model.zeroConversationLoadedBySession },
    activityBySession: { ...model.activityBySession },
    streamingBySession: { ...model.streamingBySession },
    turnEndBySession: { ...model.turnEndBySession },
    changedFilesBySession: { ...model.changedFilesBySession },
    changedFilesByTree: { ...model.changedFilesByTree },
    changedFilesLoadedByTree: { ...model.changedFilesLoadedByTree },
    sessionGitActivityBySession: { ...model.sessionGitActivityBySession },
  };
}

export function normalizeSelectedSessionId(id: string | undefined) {
  const trimmed = id?.trim();
  return trimmed || undefined;
}

export function isAbortError(error: unknown) {
  if (!error || typeof error !== "object") return false;
  const err = error as { name?: unknown; message?: unknown; code?: unknown };
  if (err.name === "AbortError" || err.name === "CanceledError") return true;
  if (err.code === "ERR_CANCELED") return true;
  if (typeof err.message === "string") {
    const msg = err.message;
    if (
      msg.includes("Fetch request has been canceled") ||
      msg.includes("FetchRequestCanceled") ||
      msg.includes("The user aborted a request") ||
      msg.includes("request has been canceled")
    ) {
      return true;
    }
  }
  return false;
}


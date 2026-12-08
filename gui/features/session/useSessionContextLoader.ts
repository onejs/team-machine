import { useCallback, useEffect, useRef, type Dispatch, type RefObject, type SetStateAction } from "react";
import type {
  ApiSessionGitActivity,
  ApiSummaryChunk,
  TeamMachineClient,
} from "../tm/api";
import {
  fetchActiveCloudSessionJSON,
  type CloudConnectionMode,
} from "../tm/cloud/cloudConnectionRuntime";
import type { TeamMachineConnection, TeamMachineViewModel } from "../tm/types";
import type { SessionRow, SummaryChunkRow } from "../tm/zeroSchema";
import { stablePayload, summarySessionFromRow } from "../tm/storeModel";
import { summaryMessages } from "./timelineModel";
import { isStopping } from "../tm/sessionView";
import { FIXTURE_ONLY } from "../tm/storeConfig";
import {
  normalizeSelectedSessionId,
  removeActiveSession,
} from "../tm/storeRuntime";
import { preload, runZeroQuery } from "../tm/zeroClient";
import { zeroClientAvailable } from "../tm/zeroClientGate";
import { summaryChunksBySession as summaryChunksBySessionQuery } from "../tm/data/summaryChunk/queries";

type UseSessionContextLoaderOptions = {
  client: TeamMachineClient;
  cloudMode: CloudConnectionMode;
  connectionStatus: TeamMachineConnection["status"];
  selectedSessionId?: string;
  setModel: Dispatch<SetStateAction<TeamMachineViewModel>>;
  sessionByIdRef: RefObject<Map<string, SessionRow>>;
  summaryChunksBySession: ReadonlyMap<string, readonly SummaryChunkRow[]>;
};

const SUMMARY_PREFETCH_TTL_MS = 5 * 60_000;
const SESSION_GIT_TIMEOUT_MS = 10_000;

// a load that lands after the user stopped the session must not repopulate the
// model the stop just cleared. the session row says so: `session.stop` marks it
// `stopping` until the daemon deletes it.
function stopRequested(sessionByIdRef: RefObject<Map<string, SessionRow>>, id: string) {
  const row = sessionByIdRef.current.get(id);
  return row !== undefined && isStopping(row);
}

async function fetchSessionGitWithTimeout(
  client: TeamMachineClient,
  cloudMode: CloudConnectionMode,
  sessionId: string,
  selfOnly: boolean,
  controller: AbortController,
): Promise<ApiSessionGitActivity> {
  let timeout: ReturnType<typeof setTimeout> | undefined;
  const clear = () => {
    if (timeout !== undefined) clearTimeout(timeout);
  };
  const promise = Promise.race([
    cloudMode === "edge"
      ? fetchActiveCloudSessionJSON<ApiSessionGitActivity>({
          sessionID: sessionId,
          path: `/api/sessions/${encodeURIComponent(sessionId)}/git`,
          query: selfOnly ? "?limit=50&self_only=true" : "?limit=50",
          signal: controller.signal,
        })
      : client.sessionGit(sessionId, 50, { signal: controller.signal }, { selfOnly }),
    new Promise<never>((_, reject) => {
      timeout = setTimeout(() => {
        reject(new Error("Loading git activity timed out"));
        controller.abort();
      }, SESSION_GIT_TIMEOUT_MS);
    }),
  ]);
  return promise.finally(clear);
}

export function useSessionContextLoader({
  client,
  cloudMode,
  connectionStatus,
  selectedSessionId,
  setModel,
  sessionByIdRef,
  summaryChunksBySession,
}: UseSessionContextLoaderOptions) {
  const summaryPreloadCleanupsRef = useRef(new Map<string, () => void>());
  const summaryPrefetchUntilRef = useRef(new Map<string, number>());
  const gitRequests = useRef(new Map<string, AbortController>());
  useEffect(() => () => {
    for (const cleanup of summaryPreloadCleanupsRef.current.values()) cleanup();
    summaryPreloadCleanupsRef.current.clear();
    summaryPrefetchUntilRef.current.clear();
  }, []);

  useEffect(() => {
    const requests = gitRequests.current;
    return () => {
      for (const controller of requests.values()) controller.abort();
      requests.clear();
    };
  }, [client, cloudMode, connectionStatus]);

  const commitSessionSummary = useCallback(
    (id: string, chunkRows: readonly SummaryChunkRow[]) => {
      if (stopRequested(sessionByIdRef, id)) {
        setModel((previous) => removeActiveSession(previous, id));
        return;
      }
      const currentSession = sessionByIdRef.current.get(id);
      setModel((previous) => {
        const next: TeamMachineViewModel = {
          ...previous,
          messagesBySession: { ...previous.messagesBySession },
          sessionContextLoadedBySession: { ...previous.sessionContextLoadedBySession },
        };
        let changed = false;
        const summarySession = currentSession ? summarySessionFromRow(currentSession) : undefined;
        const chunks = chunkRows.map((row) => row.chunk as ApiSummaryChunk);
        const messages = stablePayload(
          previous.messagesBySession[id],
          summaryMessages(id, summarySession, chunks, ""),
        );
        if (messages !== previous.messagesBySession[id]) changed = true;
        if (!previous.sessionContextLoadedBySession[id]) changed = true;
        next.messagesBySession[id] = messages;
        next.sessionContextLoadedBySession[id] = true;
        return changed ? next : previous;
      });
    },
    [sessionByIdRef, setModel],
  );

  const refreshSessionGitActivity = useCallback(
    (id: string, options?: { selfOnly?: boolean }) => {
      const sessionId = normalizeSelectedSessionId(id);
      const requests = gitRequests.current;
      if (
        !sessionId || connectionStatus !== "live" ||
        requests.has(sessionId) || stopRequested(sessionByIdRef, sessionId)
      ) return;
      if (FIXTURE_ONLY) {
        setModel((previous) => {
          const existing = previous.sessionGitActivityBySession[sessionId];
          if (existing?.status === "ready") return previous;
          return {
            ...previous,
            sessionGitActivityBySession: {
              ...previous.sessionGitActivityBySession,
              [sessionId]: {
                status: "ready",
                activity: existing?.activity ?? {
                  root_session_id: sessionId,
                  file_count: 0,
                  sessions: [],
                  commits: [],
                },
              },
            },
          };
        });
        return;
      }
      const controller = new AbortController();
      requests.set(sessionId, controller);
      setModel((previous) => ({
        ...previous,
        sessionGitActivityBySession: {
          ...previous.sessionGitActivityBySession,
          [sessionId]: { status: "loading", activity: previous.sessionGitActivityBySession[sessionId]?.activity },
        },
      }));
      const isCurrent = () =>
        requests.get(sessionId) === controller && !stopRequested(sessionByIdRef, sessionId);
      void fetchSessionGitWithTimeout(client, cloudMode, sessionId, options?.selfOnly === true, controller)
        .then(
          (activity) => {
            if (!isCurrent()) return;
            setModel((previous) => ({
              ...previous,
              sessionGitActivityBySession: {
                ...previous.sessionGitActivityBySession,
                [sessionId]: { status: "ready", activity },
              },
            }));
          },
          (cause: unknown) => {
            if (!isCurrent()) return;
            const message = (cause instanceof Error && cause.message) || "Git activity is unavailable";
            setModel((previous) => ({
              ...previous,
              sessionGitActivityBySession: {
                ...previous.sessionGitActivityBySession,
                [sessionId]: {
                  status: "error",
                  activity: previous.sessionGitActivityBySession[sessionId]?.activity,
                  message,
                },
              },
            }));
          },
        )
        .then(() => {
          if (requests.get(sessionId) === controller) requests.delete(sessionId);
        });
    },
    [client, cloudMode, connectionStatus, sessionByIdRef, setModel],
  );

  // Keep the ControlRoom's warm band, but prime the same Zero query the
  // selected-session hook uses instead of issuing one REST context request per
  // card. Cleanup releases each preload subscription after its first complete
  // result; the TTL retains the rows long enough for scrub/peek selection to
  // render synchronously from the local cache.
  const prefetchSessions = useCallback(
    (ids: string[]) => {
      // `preload` reaches for the Zero client directly, and touching it while
      // ProvideZero is disabled throws rather than returning nothing (see
      // zeroClientGate). There is also nothing to warm in that state.
      if (!zeroClientAvailable()) return;
      const now = Date.now();
      const selectedIds = ids
        .map(normalizeSelectedSessionId)
        .filter((id): id is string => !!id);
      for (const id of new Set(selectedIds)) {
        if ((summaryPrefetchUntilRef.current.get(id) ?? 0) > now) continue;
        const { complete, cleanup } = preload(
          summaryChunksBySessionQuery,
          { session_id: id },
          { ttl: SUMMARY_PREFETCH_TTL_MS },
        );
        summaryPreloadCleanupsRef.current.set(id, cleanup);
        summaryPrefetchUntilRef.current.set(id, now + SUMMARY_PREFETCH_TTL_MS);
        const release = (retain: boolean) => {
          if (summaryPreloadCleanupsRef.current.get(id) !== cleanup) return;
          summaryPreloadCleanupsRef.current.delete(id);
          cleanup();
          if (!retain) summaryPrefetchUntilRef.current.delete(id);
        };
        // `preload` deliberately warms Zero without materializing. Read the
        // completed query from that local cache before releasing it so scrub
        // cards and the peek pane receive the same summary model as selection.
        void complete
          .then(() => runZeroQuery(summaryChunksBySessionQuery, { session_id: id }))
          .then(
            (rows) => {
              if (summaryPreloadCleanupsRef.current.get(id) === cleanup) {
                commitSessionSummary(id, rows);
              }
              release(true);
            },
            () => release(false),
          );
      }
    },
    [commitSessionSummary],
  );

  useEffect(() => {
    const selectedId = normalizeSelectedSessionId(selectedSessionId);
    if (!selectedId || connectionStatus !== "live") return;
    commitSessionSummary(selectedId, summaryChunksBySession.get(selectedId) ?? []);
  }, [commitSessionSummary, connectionStatus, selectedSessionId, summaryChunksBySession]);

  return { prefetchSessions, refreshSessionGitActivity };
}

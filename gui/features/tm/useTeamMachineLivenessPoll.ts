import { useCallback, useEffect, useEffectEvent, useRef, type Dispatch, type MutableRefObject, type RefObject, type SetStateAction } from "react";
import { One } from "one";
import { TeamMachineClient, TeamMachineHttpError } from "./api";
import { frozenDemo } from './frozenDemo'
import type { TeamMachineConnection, TeamMachineViewModel } from "./types";
import {
  connectionStartupGate,
  shouldScheduleConnectionPoll,
  statusWhileOverviewPolls,
} from "./connectionStartup";
import { fixtureModel, mergePeripherals } from "./storeModel";
import { DEMO_FIXTURE } from "./storeConfig";
import { recordDiagnosticEvent } from "./diagnostics";
import { flushDeviceLogUploads, setDeviceLogUploadTarget } from "./deviceLog";
import { usePerformanceRecording } from "./rollingProfiler";
import { setAppFeedbackTarget } from "./appFeedback";
import type { CloudConnectionMode, CloudSyncState } from "./cloud/cloudConnectionRuntime";
import { useZeroConnectionState } from "./zeroClient";

const INITIAL_VERSION_TIMEOUT_MS = 2_000;
const LIVE_VERSION_TIMEOUT_MS = 5_000;
const LIVENESS_RETRY_MS = 8_000;

function isForegroundState(state: ReturnType<typeof One.AppState.current>) {
  return state === "active" || (One.platform === "macos" && state === "inactive");
}

export function useTeamMachineLivenessPoll({
  fixtureOnly,
  fixtureModelOverride,
  allowFixture,
  initialLoadDeferred,
  configReady,
  disconnected,
  client,
  refreshToken,
  cloudMode,
  cloudSyncState,
  zeroOverviewComplete,
  hasSessionRows,
  setModel,
  setConnection,
  hasLoadedLiveRef,
  refreshResolversRef,
}: {
  fixtureOnly: boolean;
  fixtureModelOverride?: TeamMachineViewModel;
  allowFixture: boolean;
  initialLoadDeferred: boolean;
  configReady: boolean;
  disconnected: boolean;
  client: TeamMachineClient;
  refreshToken: number;
  cloudMode: CloudConnectionMode;
  cloudSyncState: CloudSyncState;
  zeroOverviewComplete: boolean;
  hasSessionRows: boolean;
  setModel: Dispatch<SetStateAction<TeamMachineViewModel>>;
  setConnection: Dispatch<SetStateAction<TeamMachineConnection>>;
  hasLoadedLiveRef: RefObject<boolean>;
  refreshResolversRef: MutableRefObject<Array<() => void>>;
}) {
  const { baseUrl, token, pin } = client;
  const recordingPerformance = usePerformanceRecording();
  const edgeOverviewComplete = cloudMode === "edge" && zeroOverviewComplete;
  const zeroConnected = useZeroConnectionState().name === "connected";
  const readZeroConnected = useEffectEvent(() => zeroConnected);
  const readHasSessionRows = useEffectEvent(() => hasSessionRows);
  const updateRetryRef = useRef<() => void>(undefined);
  const probeLivenessRef = useRef<() => void>(undefined);
  useEffect(() => {
    if (!recordingPerformance || !configReady || disconnected || fixtureOnly ||
        !baseUrl || cloudMode !== "daemon") return;
    return setDeviceLogUploadTarget(baseUrl, token, pin);
  }, [baseUrl, cloudMode, configReady, disconnected, fixtureOnly, pin, recordingPerformance, token]);
  useEffect(() => {
    if (!configReady || disconnected || fixtureOnly || !baseUrl || cloudMode !== "daemon") return;
    return setAppFeedbackTarget(baseUrl, token, pin);
  }, [baseUrl, cloudMode, configReady, disconnected, fixtureOnly, pin, token]);
  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    const request = { signal: controller.signal };
    let versionFailed = false;

    async function load() {
      const startupGate = connectionStartupGate({
        fixtureOnly,
        initialLoadDeferred,
        configReady,
        baseUrl: client.baseUrl,
        disconnected,
      });
      if (startupGate === "fixture") {
        if (!DEMO_FIXTURE || fixtureModelOverride) {
          const fixture = fixtureModelOverride ?? await fixtureModel();
          if (cancelled) return;
          setModel(fixture);
        }
        setConnection({
          status: frozenDemo || DEMO_FIXTURE ? 'live' : 'fixture',
          url: client.baseUrl,
          token: client.token,
          pin: client.pin,
        });
        return;
      }
      if (startupGate === "disconnected") {
        setConnection((c) => ({ status: "disconnected", url: c.url, token: c.token, pin: c.pin }));
        return;
      }
      if (startupGate === "waiting") {
        setConnection({ status: "connecting", url: client.baseUrl, token: client.token, pin: client.pin });
        return;
      }
      if (cloudMode === "blocked") {
        setConnection({
          status: "error",
          url: client.baseUrl,
          token: client.token,
          pin: client.pin,
          error: "encrypted cloud connection is not active",
          failedStep: "app",
        });
        return;
      }
      if (cloudMode === "edge") {
        if (cloudSyncState !== "connected" || !edgeOverviewComplete) {
          setConnection({
            status: "connecting",
            url: client.baseUrl,
            token: client.token,
            pin: client.pin,
          });
          return;
        }
        hasLoadedLiveRef.current = true;
        setConnection((c) => ({
          status: "live",
          url: client.baseUrl,
          token: client.token,
          pin: client.pin,
          scopeWarning: c.scopeWarning,
        }));
        return;
      }
      if (startupGate === "missing-url") {
        setConnection({
          status: "error",
          url: client.baseUrl,
          token: client.token,
          pin: client.pin,
          error: "no daemon configured",
          failedStep: "app",
        });
        return;
      }
      setConnection((c) => ({ ...c, status: statusWhileOverviewPolls(c.status) }));
      try {
        const version = await client.version({
          ...request,
          timeoutMs: hasLoadedLiveRef.current ? LIVE_VERSION_TIMEOUT_MS : INITIAL_VERSION_TIMEOUT_MS,
        });
        if (cancelled) return;
        versionFailed = false;
        setModel((previous) => mergePeripherals(previous, version?.version));
        const firstLive = !hasLoadedLiveRef.current;
        hasLoadedLiveRef.current = true;
        setConnection((c) => ({
          status: "live",
          url: client.baseUrl,
          token: client.token,
          pin: client.pin,
          scopeWarning: c.scopeWarning,
        }));
        // just reached a daemon — ship any diagnostics backlog captured while we
        // were away/unreachable (native only; no-op on web/desktop). once per
        // fresh connection, so a steady poll doesn't re-send.
        if (firstLive) void flushDeviceLogUploads(client.baseUrl, client.token, client.pin);
      } catch (err) {
        if (cancelled) return;
        versionFailed = true;
        const message = err instanceof Error ? err.message : String(err);
        const failedStep = err instanceof TeamMachineHttpError && (err.status === 401 || err.status === 403)
          ? "daemon-auth"
          : "route";
        recordDiagnosticEvent("overview.load.error", {
          url: client.baseUrl,
          message,
          hadLoadedLive: hasLoadedLiveRef.current,
        });
        recordDiagnosticEvent("conn.liveness_poll_error", {
          url: client.baseUrl,
          error: message,
          failedStep,
          hadLoadedLive: hasLoadedLiveRef.current,
        });
        if (!hasLoadedLiveRef.current && allowFixture) {
          const fixture = fixtureModelOverride ?? await fixtureModel();
          if (cancelled) return;
          if (!readHasSessionRows()) setModel(fixture);
          setConnection({
            status: "fixture",
            url: client.baseUrl,
            token: client.token,
            pin: client.pin,
            error: message,
          });
          return;
        }
        setConnection({
          status: "error",
          url: client.baseUrl,
          token: client.token,
          pin: client.pin,
          error: message,
          failedStep,
        });
      }
    }

    const shouldPoll = cloudMode === "daemon" && shouldScheduleConnectionPoll({
      fixtureOnly,
      initialLoadDeferred,
      configReady,
      baseUrl: client.baseUrl,
      disconnected,
    });
    let active = shouldPoll && isForegroundState(One.AppState.current());
    let running = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    function updateRetry() {
      clearTimeout(retry);
      // zero's live transport already tells us when the daemon can be reached.
      // a separate HTTP probe is only needed while sync or the last probe is down.
      if (active && !running && (!readZeroConnected() || versionFailed)) {
        retry = setTimeout(runLoad, LIVENESS_RETRY_MS);
      }
    }
    async function runLoad() {
      running = true;
      await load();
      running = false;
      if (cancelled) return;
      const resolvers = refreshResolversRef.current;
      refreshResolversRef.current = [];
      for (const resolve of resolvers) resolve();
      updateRetry();
    }

    let unsubscribe: (() => void) | undefined;
    if (shouldPoll) {
      updateRetryRef.current = updateRetry;
      probeLivenessRef.current = () => {
        if (!active || running || cancelled) return;
        clearTimeout(retry);
        void runLoad();
      };
      unsubscribe = One.AppState.subscribe((state) => {
        const nextActive = isForegroundState(state);
        const resumed = !active && nextActive;
        active = nextActive;
        if (resumed && !running) {
          clearTimeout(retry);
          void runLoad();
        } else {
          updateRetry();
        }
      });
    }
    void runLoad();
    return () => {
      cancelled = true;
      controller.abort();
      updateRetryRef.current = undefined;
      probeLivenessRef.current = undefined;
      unsubscribe?.();
      clearTimeout(retry);
    };
  }, [
    allowFixture,
    client,
    cloudMode,
    cloudSyncState,
    configReady,
    disconnected,
    edgeOverviewComplete,
    fixtureOnly,
    fixtureModelOverride,
    hasLoadedLiveRef,
    initialLoadDeferred,
    refreshResolversRef,
    refreshToken,
    setConnection,
    setModel,
  ]);
  useEffect(() => {
    updateRetryRef.current?.();
  }, [zeroConnected]);
  return useCallback(() => {
    probeLivenessRef.current?.();
  }, []);
}

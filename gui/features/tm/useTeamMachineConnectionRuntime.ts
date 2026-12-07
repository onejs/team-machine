import { useCallback, useEffect, useRef, type Dispatch, type MutableRefObject, type RefObject, type SetStateAction } from "react";
import {
  TeamMachineClient,
  saveTeamMachineConfig,
} from "./api";
import { isolatedBackendUrl } from "./isolatedBackend";
import {
  isReresolvableProfile,
  loadConnectionProfile,
  connectionScopeWarning,
  activeTransport,
  resolveConnectionEndpoint,
  resolveConnectionEndpointDetailed,
  type ConnectionProfile,
} from "./connectionProfile";
import { fleetMachineForUrl } from "./fleetEndpoints";
import { isLoopbackDaemonUrl } from "./localDaemonToken";
import type { TeamMachineConnection, TeamMachineViewModel } from "./types";
import { EMPTY_MODEL, cloneModel, closeWsAfterOpen } from "./storeRuntime";
import { recordDiagnosticEvent } from "./diagnostics";
import {
  ENDPOINT_REFRESH_INTERVAL_MS,
  refreshCloudCredentials,
  refreshTunnelCredentials,
  refreshConnectionEndpoints,
} from "./endpointRefresh";
import { deviceKeyStore } from "./encryption/deviceKeyStore";
import { kickZeroReconnect } from "../session/sendModel";
import { useLatestRef } from "~/interface/tm/useStableCallback";
import { reloadApp } from "~/interface/platform/reloadApp";
import { setStoredDemoLaunch, storedDemoLaunch } from "./demoLaunchFlag";
import { subscribeForegroundRemint } from "./zeroForegroundRemint";

// while the active endpoint stays unreachable, retry profile re-resolution on this
// cadence so a late-arriving path (a VPN/tailnet link that finishes coming up a few
// seconds after launch) recovers without an app restart.
const PROFILE_RERESOLVE_RETRY_MS = 12000;
// one failed liveness poll puts the connection in error, and a coordinator blip
// (a dropped socket, a busy daemon, the phone waking) recovers within seconds.
// for this long a re-resolve only takes another route to the coordinator;
// settling for one participant narrows the app to that machine and shows the
// "only, not the fleet" warning, so it waits until the coordinator stays away.
const PARTICIPANT_FALLBACK_GRACE_MS = 20000;

// while connected to a participant, failback probes back off from 30s to 5m to avoid
// keeping radios hot and churning probes when the coordinator is down/unreachable.
const INITIAL_FAILBACK_DELAY_MS = 5000;
const MIN_FAILBACK_INTERVAL_MS = 30000;
const MAX_FAILBACK_INTERVAL_MS = 300000; // 5 minutes

export function useTeamMachineConnectionRuntime({
  client,
  connection,
  configReady,
  disconnected,
  setInitialLoadDeferred,
  setConfigReady,
  setDisconnected,
  setClient,
  setConnection,
  setModel,
  setRefreshToken,
  clientRef,
  hasLoadedLiveRef,
  subscribedSessionRef,
  pendingWsFramesRef,
  wsFlushTimerRef,
  wsRef,
  refreshResolversRef,
}: {
  client: TeamMachineClient;
  connection: TeamMachineConnection;
  configReady: boolean;
  disconnected: boolean;
  setInitialLoadDeferred: Dispatch<SetStateAction<boolean>>;
  setConfigReady: Dispatch<SetStateAction<boolean>>;
  setDisconnected: Dispatch<SetStateAction<boolean>>;
  setClient: Dispatch<SetStateAction<TeamMachineClient>>;
  setConnection: Dispatch<SetStateAction<TeamMachineConnection>>;
  setModel: Dispatch<SetStateAction<TeamMachineViewModel>>;
  setRefreshToken: Dispatch<SetStateAction<number>>;
  clientRef: RefObject<TeamMachineClient>;
  hasLoadedLiveRef: RefObject<boolean>;
  subscribedSessionRef: RefObject<string | undefined>;
  pendingWsFramesRef: RefObject<unknown[]>;
  wsFlushTimerRef: RefObject<ReturnType<typeof setTimeout> | undefined>;
  wsRef: RefObject<WebSocket | null>;
  refreshResolversRef: MutableRefObject<Array<() => void>>;
}) {
  const profileResolveBusyRef = useRef(false);
  const connectionStatusRef = useLatestRef(connection.status);
  const connectionRef = useLatestRef(connection);
  const scopeWarningRef = useRef<{ url: string; warning?: string }>(undefined);
  const lastReportedStatusRef = useRef<string | undefined>(undefined);
  const lastLiveTsRef = useRef<number>(0);

  // monitor connection status transitions and log drops/transitions
  useEffect(() => {
    const prev = lastReportedStatusRef.current;
    const current = connection.status;
    if (prev !== current) {
      const now = Date.now();
      lastReportedStatusRef.current = current;
      const carrier = activeTransport();
      recordDiagnosticEvent("conn.state_transition", {
        from: prev,
        to: current,
        url: connection.url,
        carrier,
        scopeWarning: connection.scopeWarning,
        error: connection.error,
      });
      if (current === "live") {
        lastLiveTsRef.current = now;
        if (prev && prev !== "live") {
          kickZeroReconnect(clientRef.current);
        }
      } else if (prev === "live" && current === "error") {
        recordDiagnosticEvent("conn.drop", {
          url: connection.url,
          carrier,
          error: connection.error,
          durationMsLive: lastLiveTsRef.current ? now - lastLiveTsRef.current : undefined,
        });
      }
    }
  }, [connection.error, connection.scopeWarning, connection.status, connection.url]);

  // the ONE place the participant-scope warning is derived. Every other holder of
  // the connection record carries it through, because deriving it costs a sync
  // storage read, a JSON parse and a full catalog validate, and the record is
  // replaced on every liveness poll and every socket open. A profile passed in
  // (a just-completed endpoint refresh) always re-derives; otherwise the active
  // URL is the cache key, so a steady poll reads storage zero times.
  const updateConnectionScopeWarning = useCallback(
    (profile?: ConnectionProfile | null) => {
      const { status, url } = connectionRef.current;
      let scopeWarning: string | undefined;
      if (status === "live") {
        const cached = scopeWarningRef.current;
        if (profile === undefined && cached && cached.url === url) {
          scopeWarning = cached.warning;
        } else {
          scopeWarning = connectionScopeWarning(url, profile ?? loadConnectionProfile());
          scopeWarningRef.current = { url, warning: scopeWarning };
        }
      }
      setConnection((current) =>
        current.scopeWarning === scopeWarning ? current : { ...current, scopeWarning },
      );
    },
    [connectionRef, setConnection],
  );

  const resetConnectionRuntime = useCallback(() => {
    hasLoadedLiveRef.current = false;
    subscribedSessionRef.current = undefined;
    pendingWsFramesRef.current = [];
    if (wsFlushTimerRef.current !== undefined) clearTimeout(wsFlushTimerRef.current);
    wsFlushTimerRef.current = undefined;
    const ws = wsRef.current;
    if (ws) closeWsAfterOpen(ws);
    wsRef.current = null;
  }, [
    hasLoadedLiveRef,
    pendingWsFramesRef,
    subscribedSessionRef,
    wsFlushTimerRef,
    wsRef,
  ]);

  const configureConnection = useCallback(
    (
      config: { baseUrl?: string; token?: string; pin?: string },
      options: { preserveModel?: boolean } = {},
    ) => {
      const saved = saveTeamMachineConfig(config);
      // pairing from the demo relaunches into the real fleet once the endpoint is durable.
      if (storedDemoLaunch()) {
        setStoredDemoLaunch(false);
        void Promise.resolve(saved).then(reloadApp);
        return;
      }
      const nextClient = new TeamMachineClient(config);
      setInitialLoadDeferred(false);
      setConfigReady(true);
      setDisconnected(false);
      resetConnectionRuntime();
      if (!options.preserveModel && nextClient.baseUrl !== clientRef.current.baseUrl) {
        setModel(cloneModel(EMPTY_MODEL));
      }
      setConnection({
        status: "connecting",
        url: nextClient.baseUrl,
        token: nextClient.token,
        pin: nextClient.pin,
      });
      setClient(nextClient);
    },
    [
      clientRef,
      resetConnectionRuntime,
      setClient,
      setConfigReady,
      setConnection,
      setDisconnected,
      setInitialLoadDeferred,
      setModel,
    ],
  );

  const disconnect = useCallback(() => {
    setDisconnected(true);
    resetConnectionRuntime();
    setModel(cloneModel(EMPTY_MODEL));
    setConnection((current) => ({
      status: "disconnected",
      url: current.url,
      token: current.token,
      pin: current.pin,
    }));
  }, [resetConnectionRuntime, setConnection, setDisconnected, setModel]);

  const releaseInitialLoad = useCallback(() => {
    setInitialLoadDeferred(false);
  }, [setInitialLoadDeferred]);

  const refresh = useCallback(
    () =>
      new Promise<void>((resolve) => {
        refreshResolversRef.current.push(resolve);
        setRefreshToken((n) => n + 1);
      }),
    [refreshResolversRef, setRefreshToken],
  );

  const reconnect = useCallback(
    () =>
      new Promise<void>((resolve) => {
        const current = clientRef.current;
        recordDiagnosticEvent("conn.reconnect_requested", {
          url: current.baseUrl,
          status: connectionStatusRef.current,
        });
        kickZeroReconnect(current);
        refreshResolversRef.current.push(resolve);
        if (connectionStatusRef.current !== "live" && current.baseUrl) {
          configureConnection({
            baseUrl: current.baseUrl,
            token: current.token,
            pin: current.pin,
          });
        } else {
          setRefreshToken((n) => n + 1);
        }
      }),
    // connectionStatusRef comes from useLatestRef, so the compiler cannot see that it
    // is a ref and infers it as a dependency. It is a stable useRef object, so naming
    // it changes nothing at runtime and keeps this hook memoized.
    [clientRef, configureConnection, connectionStatusRef, refreshResolversRef, setRefreshToken],
  );

  const refreshConnectionProfile = useCallback(async () => {
    const profile = await refreshConnectionEndpoints(clientRef.current, { reportErrors: true });
    if (!profile) throw new Error("No saved machine pairing is available to refresh.");
    updateConnectionScopeWarning(profile);

    // the endpoint report may have just replaced a stale LAN address. resolve
    // against that new list before asking for credentials, so a phone that
    // arrived over the tunnel can still relearn them once direct is reachable.
    // both credential groups sit behind the daemon's direct-only pairing gate,
    // so neither can be repaired over the carrier that is broken: the daemon
    // refuses a tunnelled pairing read outright, and repairing cloud through
    // cloud would make a dead credential its own recovery path.
    const { endpoint: direct } = await resolveConnectionEndpointDetailed({
      ...profile,
      transport: "direct",
    });
    if (!direct) return;
    // the tunnel PIN first: it is the route the owner needs when direct stops
    // working, and unlike cloud it needs no enrollment to become usable.
    await refreshTunnelCredentials({ endpoint: direct });
    if (!profile.cloud) return;
    await refreshCloudCredentials({ endpoint: direct, store: deviceKeyStore });
  }, [clientRef, updateConnectionScopeWarning]);

  // depends on the whole record, not just status/url: the poll and the socket
  // rebuild it, and a rebuild that lost the warning has to get it back.
  useEffect(() => {
    updateConnectionScopeWarning();
  }, [connection, updateConnectionScopeWarning]);

  // refresh enrolled endpoints to pick up DHCP address changes without pairing again.
  useEffect(() => {
    if (isolatedBackendUrl) return;
    if (connection.status !== "live") return;
    if (disconnected) return;
    const controller = new AbortController();
    const refreshEndpoints = async () => {
      // keep an enrolled machine's identity while refreshing its addresses.
      const profile = await refreshConnectionEndpoints(client, { signal: controller.signal });
      if (controller.signal.aborted || clientRef.current !== client) return;
      if (profile) updateConnectionScopeWarning(profile);
      if (client.baseUrl && client.token && !client.pin) {
        const direct = {
          baseUrl: client.baseUrl,
          token: client.token,
          transport: "direct",
        } as const;
        // and the tunnel PIN on the same cadence. `/api/endpoints` above can
        // report a new tunnel URL but never its PIN, so without this a phone
        // paired while no tunnel was running can see the route and never use it.
        void refreshTunnelCredentials({ endpoint: direct });
        void refreshCloudCredentials({ endpoint: direct, store: deviceKeyStore });
      }
    };
    void refreshEndpoints();
    const interval = setInterval(refreshEndpoints, ENDPOINT_REFRESH_INTERVAL_MS);
    return () => {
      controller.abort();
      clearInterval(interval);
    };
  }, [client, clientRef, connection.status, disconnected, updateConnectionScopeWarning]);

  // while the active endpoint is unreachable, re-resolve against the saved profile
  // and switch to whichever candidate answers now (LAN⇄tailnet at home/away, or
  // local⇄tunnel). this is what makes ONE saved pairing work everywhere: a cold
  // launch away from home connects to the now-unreachable candidate the scan-time
  // race picked (usually LAN), lands in `error`, and this fails it over to the
  // tailnet candidate — no re-scan. retried while stuck so a path that comes up a
  // few seconds late (VPN/tailnet still connecting) recovers on its own.
  useEffect(() => {
    if (isolatedBackendUrl) return;
    if (!configReady || disconnected) return;
    if (connection.status !== "error") return;
    const profile = loadConnectionProfile();
    if (!profile || !isReresolvableProfile(profile)) return;

    let cancelled = false;
    const erroredAt = Date.now();
    const attempt = () => {
      if (cancelled || profileResolveBusyRef.current) return;
      if (connectionStatusRef.current !== "error") return;
      profileResolveBusyRef.current = true;
      // only a phone on the coordinator holds out for it; one paired to a
      // participant re-resolves among that machine's routes at once.
      const coordinatorOnly =
        Date.now() - erroredAt < PARTICIPANT_FALLBACK_GRACE_MS &&
        fleetMachineForUrl(profile.fleetEndpoints, clientRef.current.baseUrl)?.role === "coordinator";
      resolveConnectionEndpoint(
        profile,
        undefined,
        undefined,
        coordinatorOnly ? { targetRole: "coordinator" } : undefined,
      )
        .then((ep) => {
          if (cancelled || !ep) return;
          const cur = clientRef.current;
          const same =
            ep.baseUrl === cur.baseUrl &&
            (ep.token || undefined) === (cur.token || undefined) &&
            (ep.pin || undefined) === (cur.pin || undefined);
          if (same) return;
          recordDiagnosticEvent("conn.reresolved", { from: cur.baseUrl, to: ep.baseUrl });
          if (ep.machine?.role === "participant" && cur.baseUrl !== ep.baseUrl) {
            recordDiagnosticEvent("conn.fallback", {
              from: cur.baseUrl,
              to: ep.baseUrl,
              transport: ep.transport,
              role: ep.machine?.role,
              label: ep.machine?.label,
              degraded: true,
            });
          }
          // Every endpoint in one saved profile reaches the same paired machine.
          // A LAN/tailnet/tunnel failover must not erase its hydrated chat cache.
          configureConnection(
            { baseUrl: ep.baseUrl, token: ep.token, pin: ep.pin },
            { preserveModel: true },
          );
        })
        .finally(() => {
          profileResolveBusyRef.current = false;
        });
    };
    attempt();
    const interval = setInterval(attempt, PROFILE_RERESOLVE_RETRY_MS);
    return () => {
      cancelled = true;
      clearInterval(interval);
    };
  }, [clientRef, configReady, configureConnection, connection.status, disconnected]);

  // while connected to a participant (degraded scope: "Connected to X only, not the fleet"):
  // periodically probe for the coordinator. A participant failover is a temporary
  // fallback; as soon as the coordinator recovers, fail back automatically so the
  // phone returns to the full fleet without an app restart.
  useEffect(() => {
    if (isolatedBackendUrl) return;
    if (!configReady || disconnected) return;
    if (connection.status !== "live") return;
    if (!connection.scopeWarning) return;
    // a Mac app connected to its own local loopback daemon should stay on
    // loopback instead of abandoning 127.0.0.1 for a remote coordinator tunnel.
    if (isLoopbackDaemonUrl(client.baseUrl)) return;

    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let nextDelay = MIN_FAILBACK_INTERVAL_MS;

    const scheduleNext = (delay: number) => {
      if (cancelled) return;
      if (timer) clearTimeout(timer);
      timer = setTimeout(checkFailback, delay);
    };

    const checkFailback = () => {
      if (cancelled) return;
      // another resolve (a foreground remint) is running: check again later
      // rather than dropping the only failback timer
      if (profileResolveBusyRef.current) {
        scheduleNext(nextDelay);
        return;
      }
      if (connectionStatusRef.current !== "live") {
        scheduleNext(nextDelay);
        return;
      }
      const profile = loadConnectionProfile();
      if (!profile || !isReresolvableProfile(profile)) {
        scheduleNext(nextDelay);
        return;
      }
      profileResolveBusyRef.current = true;
      // Probe coordinator candidates only, with 1 direct attempt to avoid churning dead LAN IPs
      resolveConnectionEndpointDetailed(profile, undefined, 1, { targetRole: "coordinator" })
        .then((result) => {
          if (cancelled) return;
          const ep = result.endpoint;
          if (!ep) {
            // Coordinator unreachable; back off up to 5 minutes
            const delay = nextDelay;
            nextDelay = Math.min(MAX_FAILBACK_INTERVAL_MS, nextDelay * 2);
            scheduleNext(delay);
            return;
          }
          const cur = clientRef.current;
          const same =
            ep.baseUrl === cur.baseUrl &&
            (ep.token || undefined) === (cur.token || undefined) &&
            (ep.pin || undefined) === (cur.pin || undefined);
          // fail back only to a newly resolved coordinator; the same or another
          // participant backs off like an unreachable coordinator
          if (!same && ep.machine?.role === "coordinator") {
            recordDiagnosticEvent("conn.failback", {
              from: cur.baseUrl,
              to: ep.baseUrl,
              transport: ep.transport,
              role: ep.machine.role,
              label: ep.machine.label,
              reason: "coordinator_recovered",
            });
            configureConnection(
              { baseUrl: ep.baseUrl, token: ep.token, pin: ep.pin },
              { preserveModel: true },
            );
          } else {
            const delay = nextDelay;
            nextDelay = Math.min(MAX_FAILBACK_INTERVAL_MS, nextDelay * 2);
            scheduleNext(delay);
          }
        })
        .catch(() => {
          const delay = nextDelay;
          nextDelay = Math.min(MAX_FAILBACK_INTERVAL_MS, nextDelay * 2);
          scheduleNext(delay);
        })
        .finally(() => {
          profileResolveBusyRef.current = false;
        });
    };

    // When the app returns to foreground, reset backoff and check promptly
    const unsubscribeForeground = subscribeForegroundRemint(() => {
      if (cancelled) return;
      nextDelay = MIN_FAILBACK_INTERVAL_MS;
      scheduleNext(1000);
    });

    scheduleNext(INITIAL_FAILBACK_DELAY_MS);

    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
      unsubscribeForeground();
    };
  }, [client.baseUrl, clientRef, configReady, configureConnection, connection.scopeWarning, connection.status, disconnected]);

  return {
    configureConnection,
    disconnect,
    releaseInitialLoad,
    refresh,
    reconnect,
    refreshConnectionProfile,
    resetConnectionRuntime,
  };
}

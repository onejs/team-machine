import { scheduleWhenIdle } from "~/interface/platform/scheduleWhenIdle"
import {
  type ReactNode,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { One, type Href, style, usePathname, useRouter } from "one";
import { Linking } from '~/interface/platform/linking'

import {
  conformanceBuildMarker,
  conformanceCommandFromLink,
  conformanceScenarioMarkerId,
  type ConformanceScenario,
  getConformanceScenario,
  setScenario,
  subscribeConformanceScenario,
} from "./conformanceScenario";
import { ConformanceScenarioContext } from "./conformanceScenarioContext";
import {
  configuredConformanceLaunchPhase,
  conformanceLaunchPhaseBehavior,
  conformanceLaunchPhaseMarkerId,
  type ConformanceLaunchPhase,
} from "./conformanceLaunchPhase";
import {
  drainBoardScrollSamples,
  parseConformanceBoardCommand,
  runConformanceBoardCommand,
} from "./conformanceBoardDriver";
import {
  drainFeedScrollSamples,
  getFeedDriverDebug,
  parseConformanceFeedCommand,
  runConformanceFeedCommand,
} from "./conformanceFeedDriver";
import {
  parseConformanceChatCommand,
  runConformanceChatCommand,
} from "./conformanceChatDriver";
import {
  CONFORMANCE_FRAME_WORKLOADS,
  CONFORMANCE_FRAME_RECEIVER_CONFIGURED_ID,
  conformanceFrameControlId,
  conformanceFrameMarkerId,
  conformanceFrameRunId,
  MAX_CONFORMANCE_FRAME_SAMPLES,
  MIN_CONFORMANCE_FRAME_SAMPLES,
  parseConformanceFrameReceiverCommand,
  postConformanceFrameExport,
  type ConformanceFrameSample,
  type ConformanceFrameReceiver,
  type ConformanceFrameRunEvent,
  type ConformanceFrameRunState,
  type ConformanceFrameWorkload,
  transitionConformanceFrameRun,
} from "./conformanceFrameSampler";


export function ConformanceScenarioBoundary({ children }: { children: ReactNode }) {
  const active = useSyncExternalStore(
    subscribeConformanceScenario,
    getConformanceScenario,
    getConformanceScenario,
  );
  const marker = conformanceBuildMarker();
  const launchPhase = marker ? configuredConformanceLaunchPhase() : undefined;
  const launchBehavior = conformanceLaunchPhaseBehavior(launchPhase);
  const [visibleLaunchPhase, setVisibleLaunchPhase] = useState<ConformanceLaunchPhase>();

  useEffect(() => {
    let cancelled = false;
    let frame: number | undefined;
    let cancelIdle: (() => void) | undefined;

    // outside a conformance launch phase the app hides the splash itself once its
    // first real content shows (launchSplash.ts)
    if (!launchPhase || launchBehavior.holdNativeSplash) {
      if (launchBehavior.reactMarker) {
        setVisibleLaunchPhase(launchBehavior.reactMarker);
      }
      return;
    }

    const revealAppFrame = () => {
      One.LaunchScreen.hide();
      if (!cancelled && launchBehavior.reactMarker) {
        setVisibleLaunchPhase(launchBehavior.reactMarker);
      }
    };

    if (launchBehavior.waitForInteractions) {
      cancelIdle = scheduleWhenIdle(() => {
        frame = requestAnimationFrame(() => {
          void revealAppFrame();
        });
      });
    } else {
      void revealAppFrame();
    }

    return () => {
      cancelled = true;
      cancelIdle?.();
      if (frame !== undefined) cancelAnimationFrame(frame);
    };
  }, [
    launchPhase,
    launchBehavior.holdNativeSplash,
    launchBehavior.reactMarker,
    launchBehavior.waitForInteractions,
  ]);

  return (
    <ConformanceScenarioContext.Provider value={active}>
      {marker ? (
        <div {...buildMarker} role="img" aria-label={marker} data-testid={marker} />
      ) : null}
      {visibleLaunchPhase ? (
        <div {...frameMarker} role="img" aria-label={`Team Machine launch phase ${visibleLaunchPhase}`} data-testid={conformanceLaunchPhaseMarkerId(visibleLaunchPhase)} />
      ) : null}
      {active && marker ? <ConformanceDriveController scenario={active} /> : null}
      {children}
    </ConformanceScenarioContext.Provider>
  );
}

function ConformanceDriveController({ scenario }: { scenario: ConformanceScenario }) {
  const [commandListenerReady, setCommandListenerReady] = useState(false);
  const router = useRouter();
  const pathname = usePathname();
  const drive = scenario.drive;
  const { activateReceiver, stageReceiver, surface, startSampling, stopSampling, exportSampling } =
    useConformanceFrameSampler();

  // a checkpoint route is entered once. some routes (a session chat under the
  // split layout) hand off to the overview, and driving them again would fight
  // that redirect forever.
  const enteredCheckpoint = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!drive || enteredCheckpoint.current === drive.checkpointId) return;
    enteredCheckpoint.current = drive.checkpointId;
    const targetPathname = drive.route.split("?")[0];
    const sessionMatch = /^\/session\/([^/]+)$/.exec(targetPathname ?? "");
    if (sessionMatch?.[1]) {
      runConformanceChatCommand({
        kind: "open",
        sessionId: decodeURIComponent(sessionMatch[1]),
        focusComposer: false,
      });
      return;
    }
    if (pathname === targetPathname) return;
    if (targetPathname === "/") {
      router.navigate("/" as Href);
    } else if (pathname === "/") {
      router.push(drive.route as Href);
    } else {
      router.replace(drive.route as Href);
    }
  }, [drive, pathname, router]);

  const submitCommand = useCallback(
    (next: string) => {
      // HID automation cannot reach the feed pane or the 1px sampler
      // controls, so the transport drives them directly. handled before the
      // receiver parser, which throws on any other frame/ command.
      const feedCommand = parseConformanceFeedCommand(next);
      if (feedCommand) {
        if (!runConformanceFeedCommand(feedCommand)) {
          throw new Error("conformance feed view is not mounted");
        }
        return;
      }
      const boardCommand = parseConformanceBoardCommand(next);
      if (boardCommand) {
        if (!runConformanceBoardCommand(boardCommand)) {
          throw new Error("conformance board view is not mounted");
        }
        return;
      }
      const chatCommand = parseConformanceChatCommand(next);
      if (chatCommand) {
        runConformanceChatCommand(chatCommand);
        return;
      }
      if (next.startsWith("frame/start/")) {
        const workload = next.slice("frame/start/".length);
        if (!(CONFORMANCE_FRAME_WORKLOADS as readonly string[]).includes(workload)) {
          throw new Error(`invalid conformance frame workload: ${workload}`);
        }
        startSampling(workload as ConformanceFrameWorkload);
        return;
      }
      if (next === "frame/stop") {
        stopSampling();
        return;
      }
      if (next === "frame/export") {
        void exportSampling();
        return;
      }
      if (stageReceiver(next)) {
        activateReceiver();
        return;
      }
      setScenario(next);
    },
    [activateReceiver, exportSampling, stageReceiver, startSampling, stopSampling],
  );

  useEffect(() => {
    const subscription = Linking.subscribe((url) => {
      const command = conformanceCommandFromLink(url);
      if (command) submitCommand(command);
    });
    setCommandListenerReady(true);
    return subscription;
  }, [submitCommand]);

  return (
    <>
      {commandListenerReady ? (
        <div {...frameMarker} role="img" aria-label="Conformance command transport ready" data-testid="conformance-controller-ready" />
      ) : null}
      <div {...frameMarker} role="img" aria-label={`Active conformance scenario ${scenario.id}`} data-testid={conformanceScenarioMarkerId(scenario.id)} />
      {surface}
    </>
  );
}

function useConformanceFrameSampler() {
  // one sampling pass: frames come from the display-linked animation frame
  // clock, recorded until stop or the sample cap.
  const sampling = useRef<{
    frame?: number;
    recording: boolean;
    samples: ConformanceFrameSample[];
    targetReported: boolean;
    startedTimestampMs: number;
    monotonicTimestampMs: number;
    unixTimestampMs: number;
  }>({ recording: false, samples: [], targetReported: false, startedTimestampMs: 0, monotonicTimestampMs: 0, unixTimestampMs: 0 });
  const [run, setRun] = useState<ConformanceFrameRunState>({ phase: "idle" });
  const [receiver, setReceiver] = useState<ConformanceFrameReceiver>();
  const pendingReceiver = useRef<ConformanceFrameReceiver | undefined>(undefined);
  const runRef = useRef<ConformanceFrameRunState>(run);
  const sequences = useRef<Record<ConformanceFrameWorkload, number>>({
    idle: 0,
    navigation: 0,
    gesture: 0,
    list: 0,
  });

  const transition = useCallback((event: ConformanceFrameRunEvent) => {
    const next = transitionConformanceFrameRun(runRef.current, event);
    runRef.current = next;
    setRun(next);
    return next;
  }, []);
  const markStarted = useCallback(
    (workload: ConformanceFrameWorkload, runId: string) => {
      transition({ kind: "start-acknowledged", workload, runId });
    },
    [transition],
  );
  const markSampleTargetReached = useCallback(
    (workload: ConformanceFrameWorkload, runId: string) => {
      transition({ kind: "sample-target-reached", workload, runId });
    },
    [transition],
  );
  const markStopped = useCallback(
    (
      workload: ConformanceFrameWorkload,
      runId: string,
      stoppedSamples: ConformanceFrameSample[],
      startedTimestampMs: number,
      stoppedTimestampMs: number,
      monotonicTimestampMs: number,
      unixTimestampMs: number,
    ) => {
      transition({
        kind: "stop-acknowledged",
        workload,
        runId,
        samples: stoppedSamples,
        samplingStartedTimestampMs: startedTimestampMs,
        samplingStoppedTimestampMs: stoppedTimestampMs,
        clockCalibration: { monotonicTimestampMs, unixTimestampMs },
      });
    },
    [transition],
  );

  const stageReceiver = useCallback((commandText: string): boolean => {
    const next = parseConformanceFrameReceiverCommand(commandText);
    if (!next) return false;
    if (runRef.current.phase !== "idle" && runRef.current.phase !== "exported") {
      throw new Error("cannot replace the frame receiver while a run is retained");
    }
    pendingReceiver.current = next;
    return true;
  }, []);

  const activateReceiver = useCallback(() => {
    if (!pendingReceiver.current) throw new Error("frame receiver was not staged");
    setReceiver(pendingReceiver.current);
    pendingReceiver.current = undefined;
  }, []);

  const start = useCallback(
    (workload: ConformanceFrameWorkload) => {
      if (!receiver) throw new Error("frame receiver is not configured");
      const sequence = sequences.current[workload] + 1;
      const expectedKind =
        workload === "list" ? "list-scroll" : workload === "idle" ? "idle-control" : workload;
      if (receiver.identity.workloadKind !== expectedKind) {
        throw new Error(
          `frame receiver is configured for ${receiver.identity.workloadKind}, not ${workload}`,
        );
      }
      const runId = receiver.identity.runId || conformanceFrameRunId(workload, sequence);
      transition({ kind: "start-requested", workload, runId });
      sequences.current[workload] = sequence;
      const pass = sampling.current;
      if (pass.frame !== undefined) cancelAnimationFrame(pass.frame);
      const record = (timestampMs: number) => {
        if (!pass.recording) return;
        if (pass.samples.length >= MAX_CONFORMANCE_FRAME_SAMPLES) {
          pass.recording = false;
          return;
        }
        const previous = pass.samples.at(-1);
        pass.samples.push({
          sequence: pass.samples.length,
          timestampMs,
          timeSincePreviousFrameMs: previous ? timestampMs - previous.timestampMs : null,
        });
        if (pass.samples.length === MIN_CONFORMANCE_FRAME_SAMPLES && !pass.targetReported) {
          pass.targetReported = true;
          markSampleTargetReached(workload, runId);
        }
        pass.frame = requestAnimationFrame(record);
      };
      pass.frame = requestAnimationFrame(() => {
        const monotonicTimestampMs = performance.now();
        pass.samples = [];
        pass.targetReported = false;
        pass.monotonicTimestampMs = monotonicTimestampMs;
        pass.unixTimestampMs = Date.now();
        pass.startedTimestampMs = monotonicTimestampMs;
        pass.recording = true;
        markStarted(workload, runId);
        pass.frame = requestAnimationFrame(record);
      });
    },
    [markSampleTargetReached, markStarted, receiver, transition],
  );

  const stop = useCallback(() => {
    const current = runRef.current;
    if (current.phase !== "running") throw new Error("frame workload is not running");
    transition({ kind: "stop-requested", runId: current.runId });
    const pass = sampling.current;
    if (pass.frame !== undefined) cancelAnimationFrame(pass.frame);
    pass.frame = undefined;
    pass.recording = false;
    markStopped(
      current.workload,
      current.runId,
      pass.samples.slice(),
      pass.startedTimestampMs,
      performance.now(),
      pass.monotonicTimestampMs,
      pass.unixTimestampMs,
    );
  }, [markStopped, transition]);

  useEffect(() => () => {
    const { frame } = sampling.current;
    if (frame !== undefined) cancelAnimationFrame(frame);
  }, []);

  const exportRun = useCallback(async () => {
    if (!receiver) throw new Error("frame receiver is not configured");
    const current = runRef.current;
    if (current.phase !== "stopped" && current.phase !== "export-failed") {
      throw new Error("frame workload must stop before export");
    }
    // feed keys ride list exports only; other workloads stay byte-identical.
    const isListRun = current.workload === "list";
    const exporting = transition({
      kind: "export-requested",
      runId: current.runId,
      identity: receiver.identity,
      feedScrollSamples: isListRun ? drainFeedScrollSamples() : undefined,
      feedDriver: isListRun ? getFeedDriverDebug() : undefined,
      boardScrollSamples: isListRun ? drainBoardScrollSamples() : undefined,
    });
    if (exporting.phase !== "exporting") throw new Error("frame export did not start");
    try {
      await postConformanceFrameExport(receiver, exporting.payload);
      transition({ kind: "export-succeeded", runId: exporting.runId });
    } catch (error) {
      transition({
        kind: "export-failed",
        runId: exporting.runId,
        error:
          error instanceof Error ? error.message : "Team Machine conformance frame export failed",
      });
    }
  }, [receiver, transition]);

  const surface = useMemo(() => {
    const canStart = Boolean(receiver) && (run.phase === "idle" || run.phase === "exported");
    const status = (() => {
      if (run.phase === "idle" || run.phase === "starting" || run.phase === "stopping") return null;
      if (run.phase === "running") {
        return (
          <>
            <div {...frameMarker} role="img" aria-label={`Recording ${run.workload} frames for ${run.runId}`} data-testid={conformanceFrameMarkerId("running", run.workload, run.runId)} />
            {run.sampleTargetReached ? (
              <div {...frameMarker} role="img" aria-label={`Sampled ${run.workload} frames for ${run.runId}`} data-testid={conformanceFrameMarkerId("sampled", run.workload, run.runId)} />
            ) : null}
          </>
        );
      }
      if (run.phase === "stopped") {
        return (
          <div {...frameMarker} role="img" aria-label={`Stopped ${run.workload} frames for ${run.runId}`} data-testid={conformanceFrameMarkerId("stopped", run.workload, run.runId)} />
        );
      }
      if (run.phase === "exporting") {
        return (
          <div {...frameMarker} role="img" aria-label={`Exporting ${run.workload} frames for ${run.runId}`} data-testid={conformanceFrameMarkerId("exporting", run.workload, run.runId)} />
        );
      }
      if (run.phase === "export-failed") {
        return (
          <div {...frameMarker} role="img" aria-label={`Export failed for ${run.workload} frames ${run.runId}: ${run.error}`} data-testid={conformanceFrameMarkerId("export-failed", run.workload, run.runId)} />
        );
      }
      return (
        <div {...frameMarker} role="img" aria-label={`Exported ${run.workload} frames for ${run.runId}`} data-testid={conformanceFrameMarkerId("exported", run.workload, run.runId)} />
      );
    })();
    return (
      <>
        {receiver ? (
          <div {...frameMarker} role="img" aria-label="Conformance frame receiver configured" data-testid={CONFORMANCE_FRAME_RECEIVER_CONFIGURED_ID} />
        ) : null}
        {status}
        {CONFORMANCE_FRAME_WORKLOADS.flatMap((workload, workloadIndex) => {
          const offset = workloadIndex * 3;
          const isCurrent = run.phase !== "idle" && run.workload === workload;
          const canStop = isCurrent && run.phase === "running" && run.sampleTargetReached;
          const canExport = isCurrent && (run.phase === "stopped" || run.phase === "export-failed");
          return [
            <FrameControl
              key={`${workload}:start`}
              label={`Start ${workload} frame sampling`}
              testId={conformanceFrameControlId("start", workload)}
              top={4 + offset}
              enabled={canStart}
              onPress={() => start(workload)}
            />,
            <FrameControl
              key={`${workload}:stop`}
              label={`Stop ${workload} frame sampling`}
              testId={conformanceFrameControlId("stop", workload)}
              top={5 + offset}
              enabled={canStop}
              onPress={stop}
            />,
            <FrameControl
              key={`${workload}:export`}
              label={`Export ${workload} frame samples`}
              testId={conformanceFrameControlId("export", workload)}
              top={6 + offset}
              enabled={canExport}
              onPress={() => void exportRun()}
            />,
          ];
        })}
      </>
    );
  }, [exportRun, receiver, run, start, stop]);

  return {
    activateReceiver,
    stageReceiver,
    surface,
    startSampling: start,
    stopSampling: stop,
    exportSampling: exportRun,
  };
}

function FrameControl({
  label,
  testId,
  top,
  enabled,
  onPress,
}: {
  label: string;
  testId: string;
  top: number;
  enabled: boolean;
  onPress: () => void;
}) {
  return (
    <div
      {...frameControl}
      style={{ top }}
      role="button"
      aria-label={label}
      aria-disabled={!enabled}
      data-testid={testId}
      onClick={enabled ? onPress : undefined}
    />
  );
}

const buildMarker = style({
  position: "absolute",
  top: 0,
  left: 0,
  width: 1,
  height: 1,
  opacity: 0.01,
  pointerEvents: "none",
});

const frameMarker = style(buildMarker, { top: 2, zIndex: 1_000_000 });

const frameControl = style({
  position: "absolute",
  left: 0,
  width: 1,
  height: 1,
  opacity: 0.01,
  zIndex: 1_000_000,
});

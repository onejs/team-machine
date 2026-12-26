import { useCallback, type Dispatch, type RefObject, type SetStateAction } from "react";
import { confirmMessageDelivery, MessageRejectedError } from './confirmMessageDelivery'
import { IS_MOBILE } from './platform'
import { showBackgroundSendFailure } from '~/interface/tm/mobile/sendFailureToast'

const sessionSendListeners = new Set<(sessionId: string) => void>()

export function onSessionSend(listener: (sessionId: string) => void): () => void {
  sessionSendListeners.add(listener)
  return () => {
    sessionSendListeners.delete(listener)
  }
}

export function notifySessionSend(sessionId: string) {
  for (const listener of sessionSendListeners) listener(sessionId)
}
import { appendDemoUserMessage, DEMO_SEND_CONFIRM_MS, replyInFrozenDemo } from './fixtureLive'
import { frozenDemo } from './frozenDemo'
import { DEMO_FIXTURE } from './storeConfig'
import {
  TeamMachineClient,
  TeamMachineHttpError,
  apiErrorDetail,
  isDefinitiveWorktreeLaunchFailure,
  apiLocalSpawnBody,
  apiRespawnSessionBody,
  apiSpawnBody,
  worktreeSpawnSessionId,
  type ApiAccountStatusRequest,
  type ApiHandoffFidelity,
  type ApiRespawnSessionResponse,
  type ApiSessionView,
  type ApiSessionSettingsOptions,
  type ApiSessionSettingsResponse,
  type PauseOp,
  type PauseResult,
  type ApiSpawnRequest,
  type ApiRespawnRequest,
  type ApiWidgetActionBody,
  type ApiWorkflowStartBody,
  type ApiWorktreeCreateBody,
  type ApiReviewAction,
  type ApiReviewReceipt,
} from "./api";
import type { LaunchProgress } from "./pendingSessionLaunch";
import type { TeamMachineViewModel } from "./types";
import type { ChatControls, RestartPolicy, SessionRow } from "./zeroSchema";
import type { TeamMachineSpeechConfig } from "./spawnModel";
import {
  addPendingMessage,
  dropDiscardedMessage,
  applySendDelivery,
  composerSendRoute,
  deleteFailedLocalMessage,
  failedControlMessage,
  isBenignZeroTransportError,
  isFailedLocalUserMessage,
  markPendingMessageFailed,
  newLocalMessageId,
  pendingUserMessage,
  reviveFailedMessage,
  sendFailureMessage,
} from "../session/sendModel";
import { observeMutation, zero } from "./zeroClient";
import { changeSession } from "./pendingSessionChanges";
import { closeFailedPendingSessionLaunch, pendingSessionLaunch } from "./pendingSessionLaunch";
import {
  activeCloudBootstrapMachineID,
  cloudConnectionMode,
  refreshActiveCloudAccountUsage,
  sendActiveCloudCommand,
  sendActiveCloudMachineCommand,
  sendActiveCloudProjectCommand,
  sendActiveCloudSessionCommandWithResult,
  stopActiveCloudSession,
  sendActiveCloudWorktreeCommand,
  transcribeActiveCloudVoice,
  type CloudConnectionMode,
} from "./cloud/cloudConnectionRuntime";
import type { CloudCommandJSON } from "./encryption/commandEnvelope";
import type { CloudCommandKind } from "./cloud/controlProtocol";
import { removeActiveSession } from "./storeRuntime";
import { nextCloudCommandID } from "./cloud/commandID";
import { randomID } from "./encryption/random";
import { confirmResume } from '~/interface/platform/confirmResume';
import { confirmResumeChildren } from '~/interface/platform/confirmResumeChildren';
import type { SendHold } from "./data/message/mutations";
import { isLive, isStopping, isTerminalOnly, isWorker, sessionStatus } from './sessionView';


type SendOptions = {
  urgent?: boolean;
  hold?: SendHold;
  messageId?: string;
  confirmDelivery?: boolean;
  machineId?: string;
  onAccepted?: () => void;
};
type StoppedReplyChoice = 'resume' | 'parent';
const CLOUD_CONNECTION_INACTIVE = "encrypted cloud connection is not active";

async function setAccountStatusWithReceipt(input: {
  operationId: string;
  machineId: string;
  provider: string;
  account: string;
  paused?: boolean;
  disabledAgents?: string[];
  issuedAtMs: number;
}): Promise<void> {
  const { queries } = await import("limesync:app/server");
  const view = zero.materialize(queries.machine.mutationReceipt({ id: input.operationId }));
  return new Promise((resolve, reject) => {
    let settled = false;
    let unsubscribe: (() => void) | undefined;
    const finish = (error?: Error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      unsubscribe?.();
      view.destroy();
      if (error) reject(error);
      else resolve();
    };
    const timer = setTimeout(
      () => finish(new Error("Account change could not be confirmed; it may still complete.")),
      60_000,
    );
    const check = (row: typeof view.data) => {
      if (row?.state === "applied") finish();
      else if (row?.state === "failed") finish(new Error(row.error || "Account change failed."));
    };
    unsubscribe = view.addListener((row, type, error) => {
      if (type === "error") finish(new Error(error?.message ?? "Account change result unavailable."));
      else check(row);
    });
    if (settled) unsubscribe();
    check(view.data);
    if (!settled) {
      void observeMutation(zero.mutate.machine.setAccountStatus(input), (error) => {
        finish(new Error(error.message));
      });
    }
  });
}

async function spawnWorktreeWithReceipt(treeId: string, options: ApiSpawnRequest): Promise<{ session_id: string }> {
  const { queries } = await import("limesync:app/server");
  const operationId = randomID();
  const body = apiSpawnBody({ ...options, requestId: options.requestId ?? randomID() });
  const view = zero.materialize(queries.machine.mutationReceipt({ id: operationId }));
  return new Promise((resolve, reject) => {
    let settled = false;
    let unsubscribe: (() => void) | undefined;
    const finish = (error?: Error, sessionId?: string) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      unsubscribe?.();
      view.destroy();
      if (error) reject(error);
      else if (sessionId) resolve({ session_id: sessionId });
      else reject(new Error("Launch result unavailable."));
    };
    const timer = setTimeout(() => finish(new Error("request timed out; the launch may still complete.")), 120_000);
    const check = (row: typeof view.data) => {
      if (row?.state === "applied") finish(undefined, row.result ?? undefined);
      else if (row?.state === "failed") {
        const failure = JSON.parse(row.error || '{}') as { status?: number; message?: string };
        const message = failure.message || "Launch failed.";
        finish(new TeamMachineHttpError(failure.status ?? 400, message, { error: message }));
      }
    };
    unsubscribe = view.addListener((row, type, error) => {
      if (type === "error") finish(new Error(error?.message ?? "Launch result unavailable."));
      else check(row);
    });
    if (settled) unsubscribe();
    check(view.data);
    if (!settled) {
      void observeMutation(zero.mutate.worktree.spawn({ operationId, treeId, bodyJson: JSON.stringify(body) }), (error) => {
        finish(new Error(error.message));
      });
    }
  });
}

export class StoppedReplyError extends Error {}

export type CreateLaunchWorktreeRequest = {
  projectId: string;
  branch: string;
  path?: string;
  base?: string;
  prepare?: boolean;
  // one logical attempt keeps this id so a retry replays the first worktree
  requestId?: string;
};

export type PendingWorktreePlan = {
  treeId?: string;
  createTree?: Omit<CreateLaunchWorktreeRequest, "requestId">;
  intent: ApiSpawnRequest;
  promptOverride?: string;
  prepare?: boolean;
  createRequestId?: string;
};

export function createPendingWorktreeLaunch(options: PendingWorktreePlan & {
  commands: Pick<ReturnType<typeof useTeamMachineActions>, "createLaunchWorktree" | "spawnSessionInTree">;
  created?: { id: string; path: string };
  prepared?: boolean;
}) {
  let created = options.created;
  let prepared = options.prepared ?? false;
  let treeRequestId = options.createRequestId ?? randomID();
  let intent = { ...options.intent, requestId: randomID() };
  return async (progress?: LaunchProgress, requestId?: string) => {
    try {
      if (options.createTree && !created) {
        await progress?.({ stage: 'creating', createRequestId: treeRequestId });
        created = await options.commands.createLaunchWorktree({
          ...options.createTree,
          requestId: treeRequestId,
        });
      }
      if (options.createTree && created && options.prepare && !prepared) {
        await progress?.({ stage: 'setup', cwd: created.path, treeId: created.id, createRequestId: treeRequestId });
        await options.commands.createLaunchWorktree({ ...options.createTree, requestId: treeRequestId, prepare: true });
        prepared = true;
      }
      const treeId = created?.id ?? options.treeId;
      if (!treeId) throw new Error("select a tree first");
      await progress?.({ stage: 'starting', cwd: created?.path, treeId, createRequestId: treeRequestId });
      return await options.commands.spawnSessionInTree(treeId, requestId ? { ...intent, requestId } : intent, options.promptOverride);
    } catch (error) {
      // renew only the refused step. a created tree and an unknown launch
      // retain custody across Retry, including a fresh encrypted transport.
      if (isDefinitiveWorktreeLaunchFailure(error)) {
        if (!created && options.createTree) treeRequestId = randomID();
        else intent = { ...intent, requestId: randomID() };
      }
      throw error;
    }
  };
}

function activeConnectionMode(): Exclude<CloudConnectionMode, "blocked"> {
  const mode = cloudConnectionMode();
  if (mode === "blocked") throw new Error(CLOUD_CONNECTION_INACTIVE);
  if (mode === "browser") throw new Error(CLOUD_CONNECTION_INACTIVE);
  return mode;
}

async function dispatchSessionCommand(options: {
  readonly mode: Exclude<CloudConnectionMode, "blocked">;
  readonly sessionID: string;
  readonly kind: CloudCommandKind;
  readonly payload: CloudCommandJSON;
  readonly commandID: string;
  readonly daemon: () => unknown | Promise<unknown>;
}) {
  if (options.mode === "edge") {
    await sendActiveCloudCommand({
      sessionID: options.sessionID,
      kind: options.kind,
      payload: options.payload,
      commandID: options.commandID,
    });
    return;
  }
  await options.daemon();
}

function throwIfCloudOnly(verb: string) {
  if (activeConnectionMode() === "edge") {
    throw new Error(`${verb} needs a direct daemon connection`);
  }
}

function cloudCommandJSON(value: unknown): CloudCommandJSON {
  const serialized = JSON.stringify(value);
  if (serialized === undefined) throw new Error("cloud command payload is not JSON");
  return JSON.parse(serialized) as CloudCommandJSON;
}

function assertCloudPlacementResult(value: CloudCommandJSON) {
  const result = cloudResultRecord(value, "session placement");
  if (result.daemon_error !== undefined) {
    const failure = cloudResultRecord(result.daemon_error, "session placement refusal");
    throw new Error(apiErrorDetail(failure.body) || String(failure.status));
  }
}

function cloudResultRecord(value: CloudCommandJSON, label: string): Record<string, CloudCommandJSON> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error(`${label} returned an invalid result`);
  }
  return value as Record<string, CloudCommandJSON>;
}

function cloudResultString(value: CloudCommandJSON, field: string, label: string) {
  const result = cloudResultRecord(value, label);
  const text = result[field];
  if (typeof text !== "string" || !text.trim()) {
    throw new Error(`${label} result is missing ${field}`);
  }
  return text;
}

// a respawn refusal keeps its HTTP status as a typed error, so launch retry
// can tell a settled refusal (mint a new request id) from an unconfirmed
// gateway answer (replay the same one). a plain Error replayed the failed
// request id forever and the chat could never start.
function cloudRespawnFailure(value: CloudCommandJSON): TeamMachineHttpError | undefined {
  const result = cloudResultRecord(value, "cloud respawn");
  if (result.daemon_error === undefined) return undefined;
  const failure = cloudResultRecord(result.daemon_error, "cloud respawn refusal");
  if (!Number.isInteger(failure.status) || Number(failure.status) < 400 || Number(failure.status) >= 600) {
    throw new Error("cloud respawn returned an invalid refusal");
  }
  return new TeamMachineHttpError(Number(failure.status), apiErrorDetail(failure.body), failure.body);
}

function cloudWorktreeResult(value: CloudCommandJSON) {
  const result = cloudResultRecord(value, "worktree command");
  if (result.daemon_error !== undefined) {
    const failure = cloudResultRecord(result.daemon_error, "worktree refusal");
    if (!Number.isInteger(failure.status) || Number(failure.status) < 400 || Number(failure.status) >= 500) {
      throw new Error("worktree command returned an invalid refusal");
    }
    throw new TeamMachineHttpError(Number(failure.status), apiErrorDetail(failure.body), failure.body);
  }
  return value;
}

export async function writeCheckoutReview(client: TeamMachineClient, id: string, action: ApiReviewAction, requestId: string) {
  if (cloudConnectionMode() !== "edge") return client.writeWorktreeReview(id, action, requestId);
  return cloudWorktreeResult(await sendActiveCloudWorktreeCommand({
    worktreeID: id,
    kind: "worktree-review",
    payload: { worktree_id: id, body: cloudCommandJSON({ ...action, request_id: requestId }) },
    commandID: nextCloudCommandID(id, "worktree-review"),
  })) as ApiReviewReceipt;
}

type UseTeamMachineActionsInput = {
  client: TeamMachineClient;
  modelRef: RefObject<TeamMachineViewModel>;
  sessionByIdRef: RefObject<Map<string, SessionRow>>;
  setModel: Dispatch<SetStateAction<TeamMachineViewModel>>;
  setSpeechConfig: (config: TeamMachineSpeechConfig) => void;
  dropTerminalInputLane: (sessionID: string) => void;
};

function optionalText(value: string | undefined) {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
}

function optionalSessionText(value: string | null | undefined) {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
}

async function loadServerQueries() {
  const { queries } = await import("limesync:app/server");
  return queries;
}

export function useTeamMachineActions({
  client,
  modelRef,
  sessionByIdRef,
  setModel,
  setSpeechConfig,
  dropTerminalInputLane,
}: UseTeamMachineActionsInput) {
  // the one composer send path. Zero owns the outgoing row: the mutator writes
  // it locally, the daemon seeds and settles the same id, and the feed reads it
  // from the ordinary message query. Nothing here awaits the daemon or paints a
  // React bubble.
  //
  // the encrypted cloud edge is the one carrier with no daemon replica to seed,
  // so there the row is drawn locally and settled by the addressed cloud
  // command's own result.
  //
  // forwarding and other explicit message actions must never be reinterpreted
  // as an answer just because the destination is currently awaiting input; the
  // ordinary composer still routes through sendToSession below.
  const sendMessageToSession = useCallback(
    async (
      sessionId: string,
      text: string,
      id = newLocalMessageId(sessionId),
      options: SendOptions = {},
    ) => {
      const trimmed = text.trim();
      if (!trimmed) return;
      notifySessionSend(sessionId);
      // the demo fixture has no daemon to deliver to: exercise the same optimistic
      // pending -> settled send path real sessions use, with a current-visit timestamp.
      const demoNowMs = frozenDemo?.nowMs ?? DEMO_FIXTURE?.now();
      if (demoNowMs !== undefined) {
        const sentAt = Date.now();
        const pending = pendingUserMessage(id, trimmed, sentAt);
        setModel((previous) =>
          reviveFailedMessage(addPendingMessage(previous, sessionId, pending), sessionId, id),
        );
        if (frozenDemo || DEMO_FIXTURE) replyInFrozenDemo(sessionId);
        options.onAccepted?.();
        setTimeout(() => {
          setModel((previous) =>
            appendDemoUserMessage(previous, sessionId, id, trimmed, sentAt),
          );
        }, DEMO_SEND_CONFIRM_MS);
        return;
      }
      const cloudMode = cloudConnectionMode();
      if (cloudMode === "blocked") {
        const error = new Error(CLOUD_CONNECTION_INACTIVE);
        setModel((previous) =>
          addPendingMessage(previous, sessionId, failedControlMessage(trimmed, error)),
        );
        throw error;
      }
      if (cloudMode === "edge" && options.urgent) {
        const error = new Error("Interrupt needs a direct daemon connection");
        setModel((previous) =>
          addPendingMessage(previous, sessionId, failedControlMessage(trimmed, error)),
        );
        throw error;
      }
      if (cloudMode === "edge") {
        const pending = pendingUserMessage(id, trimmed, Date.now());
        setModel((previous) =>
          reviveFailedMessage(addPendingMessage(previous, sessionId, pending), sessionId, id),
        );
        options.onAccepted?.();
        const failPending = (error: unknown, status?: "failed" | "offline") => {
          const acceptance = status === "failed"
            ? "Accepted by Team Machine"
            : status === "offline" ? "Send not accepted" : "Acceptance unconfirmed";
          const message = `${acceptance}. ${sendFailureMessage(error)}`;
          setModel((previous) =>
            markPendingMessageFailed(previous, sessionId, id, message),
          );
        };
        const deliver = async () => {
          let result: Record<string, unknown>;
          try {
            result = cloudResultRecord(
              await sendActiveCloudSessionCommandWithResult({
                sessionID: sessionId,
                machineID: options.machineId,
                kind: "send",
                payload: { text: trimmed, ...(options.hold ? { hold: options.hold } : null) },
                commandID: id,
              }),
              "send",
            );
          } catch (error) {
            failPending(error);
            throw error;
          }
          const status = result.status;
          if (typeof status !== "string" || !status.trim()) {
            const error = new Error("send result is missing status");
            failPending(error);
            throw error;
          }
          const reason = result.reason;
          if (status === "failed" || status === "offline") {
            const error = new MessageRejectedError(typeof reason === "string" ? reason : "Message delivery failed");
            failPending(error, status);
            throw error;
          }
          const question = result.question;
          setModel((previous) =>
            applySendDelivery(previous, sessionId, id, {
              status,
              ...(typeof reason === "string" ? { reason } : {}),
              ...(typeof question === "string" ? { question } : {}),
            }),
          );
        };
        if (options.confirmDelivery) await deliver();
        else void deliver().catch(() => showBackgroundSendFailure(sessionId));
        return;
      }
      const submit = (onError?: Parameters<typeof observeMutation>[1]) => {
        const mutation = zero.mutate.message.send({
          id,
          sessionId,
          text: trimmed,
          tsMs: Date.now(),
          ...(options.urgent ? { priority: 'urgent' } : null),
          ...(options.hold ? { hold: options.hold } : null),
        });
        void observeMutation(mutation, (error) => {
          if (isBenignZeroTransportError(error)) return;
          const pending = pendingUserMessage(id, trimmed, Date.now());
          const reason = error.scope === "client" || error.kind === "app"
            ? "Send rejected"
            : "Acceptance unconfirmed";
          setModel((previous) =>
            markPendingMessageFailed(
              addPendingMessage(previous, sessionId, pending),
              sessionId, id, `${reason}. ${sendFailureMessage(error)}`,
            ),
          );
          onError?.(error);
        });
        return mutation.client;
      };
      if (options.confirmDelivery) await confirmMessageDelivery(id, submit, options.onAccepted);
      else if (IS_MOBILE) {
        void confirmMessageDelivery(id, submit).catch((error) => {
          if (error instanceof MessageRejectedError) showBackgroundSendFailure(sessionId);
        });
      } else void submit();
    },
    [setModel],
  );

  const answerSession = useCallback(async (sessionId: string, option: { label: string; index?: number; requestId?: string }) => {
    const label = option.label.trim();
    if (!label) return;
    notifySessionSend(sessionId);
    const cloudMode = cloudConnectionMode();
    if (option.requestId) {
      if (cloudMode === "blocked") throw new Error(CLOUD_CONNECTION_INACTIVE);
      const payload: { request_id: string } & ({ text: string } | { option_index: number }) = option.index === undefined
        ? { request_id: option.requestId, text: label }
        : { request_id: option.requestId, option_index: option.index };
      if (cloudMode === "edge") {
        cloudResultRecord(await sendActiveCloudSessionCommandWithResult({
          sessionID: sessionId,
          kind: "answer",
          payload,
          commandID: nextCloudCommandID(sessionId, "answer"),
        }), "answer");
      } else {
        await client.answerRequest(sessionId, payload);
      }
      return;
    }
    if (cloudMode === "blocked") {
      setModel((previous) =>
        addPendingMessage(
          previous,
          sessionId,
          failedControlMessage(label, new Error(CLOUD_CONNECTION_INACTIVE)),
        ),
      );
      return;
    }
    try {
      if (cloudMode === "edge") {
        await sendActiveCloudCommand({
          sessionID: sessionId,
          kind: "answer",
          payload: option.index === undefined ? { option_label: label } : { option_index: option.index },
          commandID: nextCloudCommandID(sessionId, "answer"),
        });
      } else {
        void observeMutation(
          zero.mutate.session.answer(
            option.index === undefined
              ? { id: sessionId, optionLabel: label }
              : { id: sessionId, optionIndex: option.index },
          ),
          (error) => {
            if (isBenignZeroTransportError(error)) return;
            const failed = failedControlMessage(label, error);
            setModel((previous) => addPendingMessage(previous, sessionId, failed));
          },
        );
      }
    } catch (error) {
      const failed = failedControlMessage(label, error);
      setModel((previous) =>
        addPendingMessage(
          previous,
          sessionId,
          failed,
        ),
      );
    }
  }, [client, setModel]);

  const sendToSession = useCallback(
    async (sessionId: string, text: string, options: SendOptions = {}) => {
      const session = sessionByIdRef.current.get(sessionId);
      const trimmed = text.trim();
      if (!trimmed) return;
      const route = composerSendRoute(session, trimmed);
      if (route === "send") {
        await sendMessageToSession(sessionId, trimmed, options.messageId, options);
        return;
      }
      if (route === "answer" && session?.pending_question) {
        const { request_id, options, accepts_text } = session.pending_question;
        if (options?.length && !accepts_text) throw new Error("Choose an option in the pending request.");
        return answerSession(sessionId, { label: trimmed, requestId: request_id });
      }
      notifySessionSend(sessionId);

      const cloudMode = cloudConnectionMode();
      if (cloudMode === "blocked") {
        const error = new Error(CLOUD_CONNECTION_INACTIVE);
        setModel((previous) =>
          addPendingMessage(
            previous,
            sessionId,
            failedControlMessage(trimmed, error),
          ),
        );
        throw error;
      }
      try {
        if (cloudMode === "edge") {
          if (route === "command") {
            await sendActiveCloudCommand({
              sessionID: sessionId,
              kind: "command",
              payload: { text: trimmed },
              commandID: nextCloudCommandID(sessionId, "command"),
            });
          } else {
            await sendActiveCloudCommand({
              sessionID: sessionId,
              kind: "answer",
              payload: { text: trimmed },
              commandID: nextCloudCommandID(sessionId, "answer"),
            });
          }
        } else {
          const result = route === "command"
            ? zero.mutate.session.command({ id: sessionId, text: trimmed })
            : zero.mutate.session.answer({ id: sessionId, text: trimmed });
          void observeMutation(result, (error) => {
            if (isBenignZeroTransportError(error)) return;
            const failed = failedControlMessage(trimmed, error);
            setModel((previous) => addPendingMessage(previous, sessionId, failed));
          });
        }
      } catch (error) {
        const failed = failedControlMessage(trimmed, error);
        setModel((previous) =>
          addPendingMessage(
            previous,
            sessionId,
            failed,
          ),
        );
        throw error;
      }
    },
    [answerSession, sendMessageToSession, sessionByIdRef, setModel],
  );

  // a failed send, or a queued one sent now: the same id goes again with no
  // hold, so the Zero row flips back to `sending` and the daemon takes any
  // waiting copy back out of the mailbox before delivering.
  const resendMessage = useCallback(
    (sessionId: string, messageId: string, text: string) => {
      const trimmed = text.trim();
      if (!trimmed) return;
      // control submissions have no transport message id to replay. remove only
      // their failed local row, then re-run the command/answer route once.
      if (messageId.startsWith("local:control:")) {
        setModel((previous) => deleteFailedLocalMessage(previous, sessionId, messageId));
        sendToSession(sessionId, trimmed);
        return;
      }
      sendMessageToSession(sessionId, trimmed, messageId);
    },
    [sendMessageToSession, sendToSession, setModel],
  );

  const discardMessage = useCallback(
    (sessionId: string, messageId: string) => {
      const item = (modelRef.current.activityBySession[sessionId] ?? []).find(
        (candidate) => candidate.id === messageId,
      );
      setModel((previous) => dropDiscardedMessage(previous, sessionId, messageId));
      if (item && isFailedLocalUserMessage(item)) return;
      void observeMutation(zero.mutate.message.discard({ id: messageId, sessionId }));
    },
    [modelRef, setModel],
  );

  // the stop mutator moves the row to `stopping` at once, which is what takes
  // the card off every board; the daemon then deletes the row, or restores it
  // and reports `mutation.failed` into the session's feed.
  const stopSession = useCallback(async (sessionId: string) => {
    if (sessionId.startsWith("pending-session-")) {
      const pending = pendingSessionLaunch(sessionId);
      if (!pending) return;
      if (!pending.sessionId) {
        if (!(await closeFailedPendingSessionLaunch(sessionId))) throw new Error("Chat is still starting.");
        return;
      }
      sessionId = pending.sessionId;
    }
    let stopping: Promise<void>;
    if (activeConnectionMode() === "edge") {
      stopping = stopActiveCloudSession({
        sessionID: sessionId,
        commandID: nextCloudCommandID(sessionId, "stop"),
      });
    } else {
      const queries = await loadServerQueries();
      const view = zero.materialize(queries.session.sessionById({ id: sessionId }));
      let failStop!: (error: Error) => void;
      let acknowledgeStop!: () => void;
      stopping = new Promise<void>((resolve, reject) => {
        let settled = false;
        let sawStopping = false;
        let acknowledged = false;
        let missing = false;
        let unsubscribe: (() => void) | undefined;
        const finish = (error?: Error) => {
          if (settled) return;
          settled = true;
          unsubscribe?.();
          view.destroy();
          if (error) reject(error);
          else resolve();
        };
        failStop = finish;
        acknowledgeStop = () => {
          acknowledged = true;
          if (missing) finish();
        };
        unsubscribe = view.addListener((row, resultType, error) => {
          missing = !row && resultType === "complete";
          if (resultType === "error") {
            finish(new Error(error?.message ?? "Session stop subscription failed"));
          } else if ((missing && (acknowledged || sawStopping)) || row?.state === "exited") {
            finish();
          } else if (row?.state === "stopping") {
            sawStopping = true;
          } else if (row && sawStopping) {
            finish(new Error("Session could not be stopped"));
          }
        });
        if (settled) unsubscribe();
      });
      let mutationFailed = false;
      void observeMutation(zero.mutate.session.stop({ id: sessionId }), (error) => {
        mutationFailed = true;
        if (!isBenignZeroTransportError(error)) failStop(new Error(error.message));
      }).then(() => {
        if (!mutationFailed) acknowledgeStop();
      });
    }
    dropTerminalInputLane(sessionId);
    setModel((previous) => removeActiveSession(previous, sessionId));
    await stopping;
  }, [dropTerminalInputLane, setModel]);

  // A stopped session's Zero row is DELETED rather than marked exited
  // (`write_session_dismiss`, src/sync/writer.rs), so neither the synced session
  // list nor the by-id query can answer for it. The daemon still holds the
  // archived record, and its parent is the only place a dead inbox, share, or
  // notification link can send the reader. Read once, only after a chat open has
  // already failed: an action-time lookup, never a read cache.
  const resolveClosedSessionParent = useCallback(
    async (sessionId: string): Promise<string | undefined> => {
      try {
        const session = await client.session(sessionId);
        return session.parent_id?.trim() || undefined;
      } catch {
        return undefined;
      }
    },
    [client]
  );

  const respawnSession = useCallback(async (
    session: SessionRow,
    selection: ApiRespawnRequest,
  ) => {
    const options = { ...selection, requestId: selection.requestId ?? randomID() };
    const body = apiRespawnSessionBody(options);
    const cloudMode = activeConnectionMode();
    let result: ApiRespawnSessionResponse;
    if (cloudMode === "edge") {
      if (selection.resume && !session.machine_id) {
        throw new Error("Cannot resume a session without its owning machine");
      }
      const raw = await sendActiveCloudSessionCommandWithResult({
        sessionID: session.id,
        machineID: selection.resume ? session.machine_id ?? undefined : undefined,
        kind: "respawn",
        payload: cloudCommandJSON(body),
        commandID: nextCloudCommandID(session.id, "respawn"),
      });
      const failure = cloudRespawnFailure(raw);
      if (failure) throw failure;
      const response = cloudResultRecord(raw, "cloud respawn");
      if (
        typeof response.new_id !== "string" ||
        !response.new_id.trim() ||
        typeof response.resumed !== "boolean" ||
        (response.old_id !== null && typeof response.old_id !== "string")
      ) {
        throw new Error("cloud respawn returned an invalid result");
      }
      result = {
        old_id: response.old_id,
        new_id: response.new_id,
        resumed: response.resumed,
      };
      if (selection.resumeMode === 'check') {
        const check = cloudResultRecord(response.resume_check, 'resume check');
        if (
          (check.reason !== null && typeof check.reason !== 'string') ||
          (check.account !== null && typeof check.account !== 'string') ||
          !Array.isArray(check.accounts) || check.accounts.some((account) => typeof account !== 'string')
        ) throw new Error('The owning machine returned an invalid resume check.');
        result.resume_check = { reason: check.reason, account: check.account, accounts: check.accounts };
      }
    } else {
      try {
        result = await client.respawnSession(session.id, options);
      } catch (error) {
        if (!(error instanceof TeamMachineHttpError) || error.status !== 400) throw error;
        const reason = apiErrorDetail(error.body);
        if (!reason.includes("only a human can restart it") &&
            !reason.includes("automatic relaunch is refused")) throw error;
        if (!IS_MOBILE) throw new Error("Pair this device with Team Machine, then try again.");
        const { completeDirectPairing } = await import("~/interface/tm/mobile/cloudDevicePairing");
        if (!await completeDirectPairing(client)) throw new Error("Scan the pairing code on your computer.");
        result = await client.respawnSession(session.id, options);
      }
    }
    if (selection.resumeMode === 'check' || selection.keepOriginal) return result;
    dropTerminalInputLane(session.id);
    if (!result.resumed || result.new_id !== session.id) {
      setModel((previous) => removeActiveSession(previous, session.id));
    }
    return result;
  }, [client, dropTerminalInputLane, setModel]);

  // restart keeps the agent's conversation, in place on its own machine
  const restartSession = useCallback(
    (session: SessionRow) => respawnSession(session, { resume: true }),
    [respawnSession],
  );

  // a native resume injects no prompt, so resuming the closed children after
  // the parent starts them quietly. ask first, since an agent
  // with twenty children should not push them all back to work unasked.
  const resumeSession = useCallback(
    async (session: SessionRow, includeChildren = true) => {
      const result = await respawnSession(session, { resume: true, resumeMode: 'check' });
      const check = result.resume_check;
      if (!check) throw new Error('The owning machine needs an update before this session can resume.');
      let resumed: ApiRespawnSessionResponse | undefined;
      if (!check.reason) {
        resumed = await respawnSession(session, { resume: true });
      } else {
        const choice = await confirmResume(session.slug || session.id, check);
        if (!choice) return;
        resumed = await respawnSession(session, { resume: true, confirmResume: true, account: choice.account });
      }
      if (!includeChildren) return resumed;
      const closedChildren = (await client.sessions().catch((): ApiSessionView[] => [])).filter(
        (row) => row.parent_id === session.id && row.state === 'exited',
      );
      if (closedChildren.length && (await confirmResumeChildren(session.slug || session.id, closedChildren.length))) {
        await Promise.allSettled(
          closedChildren.map((child) => respawnSession(child as unknown as SessionRow, { resume: true })),
        );
      }
      return resumed;
    },
    [client, respawnSession],
  );

  const sendReply = useCallback(async (
    sessionId: string,
    text: string,
    chooseRecovery: () => Promise<StoppedReplyChoice | undefined>,
    onAccepted: () => void,
  ) => {
    const sessions = () => sessionByIdRef.current;
    const original = sessions().get(sessionId);
    if (composerSendRoute(original, text.trim()) !== 'send') {
      return sendToSession(sessionId, text);
    }
    const messageId = newLocalMessageId(sessionId);
    try {
      // a stopped worker and a just-resumed worker may have no live edge route.
      await sendMessageToSession(sessionId, text, messageId, {
        confirmDelivery: true,
        onAccepted,
        machineId: original && !isLive(original) && isWorker(original) ? original.machine_id ?? undefined : undefined,
      });
      return;
    } catch (error) {
      const target = sessions().get(sessionId);
      if (!(error instanceof MessageRejectedError) || !target || isLive(target) || !isWorker(target)) throw error;
    }

    const choice = await chooseRecovery();
    if (!choice) throw new StoppedReplyError('');
    const target = sessions().get(sessionId);
    if (!target) throw new StoppedReplyError('Agent is unavailable');
    let destination: string;
    let machineId: string | undefined;
    if (choice === 'resume') {
      if (isLive(target)) destination = target.id;
      else {
        const resumed = await resumeSession(target, false).catch(() => {
          throw new StoppedReplyError('Couldn’t resume agent');
        });
        if (!resumed) throw new StoppedReplyError('');
        destination = resumed.new_id;
        machineId = target.machine_id ?? undefined;
      }
    } else {
      const now = Date.now();
      const visited = new Set([sessionId]);
      let parent = target.parent_id ? sessions().get(target.parent_id) : undefined;
      while (parent && !visited.has(parent.id)) {
        const lastActive = Math.max(parent.started_at_ms ?? 0, parent.last_state_change_ms ?? 0,
          parent.last_action_ts_ms ?? 0, parent.last_agent_message_ts_ms ?? 0);
        if (isLive(parent) && !isStopping(parent) && isWorker(parent) && !isTerminalOnly(parent)
          && parent.live !== false && (sessionStatus(parent) === 'working' || now - lastActive <= 3_600_000)) break;
        visited.add(parent.id);
        parent = parent.parent_id ? sessions().get(parent.parent_id) : undefined;
      }
      if (!parent || visited.has(parent.id)) throw new StoppedReplyError('No active parent');
      destination = parent.id;
    }
    await sendMessageToSession(destination, text, undefined, { confirmDelivery: true, machineId }).catch(() => {
      throw new StoppedReplyError('Message not sent');
    });
    discardMessage(sessionId, messageId);
  }, [discardMessage, resumeSession, sendMessageToSession, sendToSession, sessionByIdRef]);

  const detachSession = useCallback(async (sessionId: string) => {
    if (activeConnectionMode() === "edge") {
      const result = await sendActiveCloudSessionCommandWithResult({
        sessionID: sessionId,
        kind: "detach",
        payload: {},
        commandID: nextCloudCommandID(sessionId, "detach"),
      });
      assertCloudPlacementResult(result);
      return;
    }
    return client.detachSession(sessionId);
  }, [client]);

  const organizeSession = useCallback(async (sessionId: string, parentId: string) => {
    if (activeConnectionMode() === "edge") {
      const result = await sendActiveCloudSessionCommandWithResult({
        sessionID: sessionId,
        kind: "organize",
        payload: { parent: parentId },
        commandID: nextCloudCommandID(sessionId, "organize"),
      });
      assertCloudPlacementResult(result);
      return;
    }
    await client.organizeSession(sessionId, parentId);
  }, [client]);

  const moveSessionToMachine = useCallback(async (sessionId: string, machineId: string) => {
    if (activeConnectionMode() === "edge") {
      const result = await sendActiveCloudSessionCommandWithResult({
        sessionID: sessionId,
        kind: "move-to-machine",
        payload: { machine_id: machineId },
        commandID: nextCloudCommandID(sessionId, "move-to-machine"),
      });
      assertCloudPlacementResult(result);
      return;
    }
    try {
      await client.moveSessionToMachine(sessionId, machineId);
    } catch (error) {
      if (error instanceof TeamMachineHttpError) {
        const detail = apiErrorDetail(error.body);
        if (detail) throw new Error(detail);
      }
      throw error;
    }
  }, [client]);

  const renameSession = useCallback(async (sessionId: string, name: string) => {
    throwIfCloudOnly("Rename");
    return client.renameSession(sessionId, name);
  }, [client]);

  const updateSessionSettings = useCallback(async (
    session: SessionRow,
    settings: ApiSessionSettingsOptions,
  ): Promise<ApiSessionSettingsResponse> => {
    const body = {
      runner: settings.runner,
      ...(settings.options && Object.keys(settings.options).length
        ? { options: settings.options }
        : null),
      ...(settings.interrupt ? { interrupt: true } : null),
    };
    const send = async (): Promise<ApiSessionSettingsResponse> => {
      if (activeConnectionMode() !== "edge") return client.updateSessionSettings(session.id, settings);
      const response = cloudResultRecord(
        await sendActiveCloudSessionCommandWithResult({
          sessionID: session.id,
          kind: "session-settings",
          payload: cloudCommandJSON(body),
          commandID: nextCloudCommandID(session.id, "session-settings"),
        }),
        "cloud session settings",
      );
      if (
        typeof response.runner !== "string" ||
        !response.runner.trim() ||
        typeof response.options !== "object" ||
        response.options === null ||
        Array.isArray(response.options)
      ) {
        throw new Error("cloud session settings returned an invalid result");
      }
      return response as ApiSessionSettingsResponse;
    };
    return changeSession(
      session.id,
      { runner: settings.runner, runner_options: settings.options ?? {} },
      send,
      (result) => ({ runner: result.runner, runner_options: result.options as Record<string, string | boolean> }),
    );
  }, [client]);

  const spawnSessionInTree = useCallback(
    async (
      treeId: string,
      intent: ApiSpawnRequest,
      promptOverride?: string,
    ) => {
      const cloudMode = activeConnectionMode();
      const spawnOptions = {
        ...intent,
        promptOverride: optionalText(promptOverride),
      };
      const result = cloudMode === "edge"
        ? cloudWorktreeResult(await sendActiveCloudWorktreeCommand({
            worktreeID: treeId,
            kind: "worktree-spawn",
            payload: {
              worktree_id: treeId,
              options: cloudCommandJSON(apiSpawnBody(spawnOptions)),
            },
            commandID: nextCloudCommandID(treeId, "worktree-spawn"),
          }))
        : await spawnWorktreeWithReceipt(treeId, spawnOptions);
      return worktreeSpawnSessionId(result);
    },
    [],
  );

  const createLaunchWorktree = useCallback(
    async (request: CreateLaunchWorktreeRequest) => {
      const cloudMode = activeConnectionMode();
      const branch = request.branch.trim();
      if (!branch) throw new Error("branch is required");
      const body: ApiWorktreeCreateBody = {
        branch,
        path: optionalText(request.path),
        base: optionalText(request.base),
        ...(request.prepare ? { prepare: true } : null),
      };
      const worktreeResult = cloudMode === "edge"
        ? cloudWorktreeResult(await sendActiveCloudProjectCommand({
            projectID: request.projectId,
            kind: "worktree-create",
            payload: {
              project_id: request.projectId,
              body: cloudCommandJSON({ ...body, request_id: request.requestId }),
            },
            commandID: nextCloudCommandID(request.projectId, "worktree-create"),
          }))
        : await client.createWorktree(request.projectId, body, request.requestId);
      const result = cloudCommandJSON(worktreeResult);
      return {
        id: cloudResultString(result, "worktree_id", "worktree create"),
        path: cloudResultString(result, "path", "worktree create"),
      };
    },
    [client],
  );

  const startWorkflow = useCallback(
    (sessionId: string, body: ApiWorkflowStartBody) => {
      const cloudMode = cloudConnectionMode();
      if (cloudMode === "blocked") {
        return Promise.reject(new Error(CLOUD_CONNECTION_INACTIVE));
      }
      if (cloudMode === "edge") {
        return sendActiveCloudSessionCommandWithResult({
          sessionID: sessionId,
          kind: "workflow-start",
          payload: cloudCommandJSON(body),
          commandID: nextCloudCommandID(sessionId, `workflow-start-${body.workflow_id}`),
        }) as ReturnType<TeamMachineClient["startWorkflow"]>;
      }
      return client.startWorkflow(sessionId, body);
    },
    [client],
  );

  const getWorkflowRun = useCallback(
    (sessionId: string, runId: string) => {
      const cloudMode = cloudConnectionMode();
      if (cloudMode === "blocked") {
        return Promise.reject(new Error(CLOUD_CONNECTION_INACTIVE));
      }
      if (cloudMode === "edge") {
        return sendActiveCloudSessionCommandWithResult({
          sessionID: sessionId,
          kind: "workflow-status",
          payload: { run_id: runId },
          commandID: nextCloudCommandID(sessionId, `workflow-status-${runId}`),
        }) as ReturnType<TeamMachineClient["workflowRun"]>;
      }
      return client.workflowRun(sessionId, runId);
    },
    [client],
  );

  const spawnSiblingWithOptions = useCallback(async (
    session: SessionRow,
    options: ApiSpawnRequest,
    // swipe-added children reuse the sibling machinery but attach under the
    // swiped session instead of beside it. undefined keeps sibling behavior.
    parentIdOverride?: string,
  ) => {
    const cloudMode = activeConnectionMode();
    const cwd = optionalSessionText(session.cwd);
    const worktreeId = optionalSessionText(session.worktree_id);
    if (!cwd && !worktreeId) throw new Error("session has no launchable working directory");
    // carry the parent session through both spawn routes.
    const parentId = parentIdOverride !== undefined
      ? optionalText(parentIdOverride)
      : optionalSessionText(session.parent_id);
    const spawnOptions = { ...options, ...(parentId ? { parentId } : null) };
    let sessionId: string;
    if (cloudMode === "edge") {
      if (worktreeId) {
        const result = cloudWorktreeResult(await sendActiveCloudWorktreeCommand({
          worktreeID: worktreeId,
          kind: "worktree-spawn",
          payload: {
            worktree_id: worktreeId,
            options: cloudCommandJSON(apiSpawnBody(spawnOptions)),
          },
          commandID: nextCloudCommandID(session.id, "sibling-worktree-spawn"),
        }));
        sessionId = worktreeSpawnSessionId(result);
      } else {
        const machineID = optionalSessionText(session.machine_id);
        if (!machineID) throw new Error("cloud session has no owning machine");
        sessionId = cloudResultString(
          await sendActiveCloudMachineCommand({
            machineID,
            kind: "spawn",
            payload: cloudCommandJSON(apiLocalSpawnBody({ ...spawnOptions, cwd: cwd!, parentId })),
            commandID: nextCloudCommandID(session.id, "sibling-spawn"),
          }),
          "session_id",
          "cloud spawn",
        );
      }
    } else {
      sessionId = worktreeId
        ? worktreeSpawnSessionId(await spawnWorktreeWithReceipt(worktreeId, spawnOptions))
        : (await client.spawnSession({
            cwd: cwd!,
            ...spawnOptions,
            parentId,
          })).session_id;
    }
    return sessionId;
  }, [client]);

  const spawnSiblingSession = useCallback(async (
    session: SessionRow,
    intent: ApiSpawnRequest,
    prompt: string,
  ) => {
    const promptOverride = optionalText(prompt);
    return spawnSiblingWithOptions(session, {
      ...intent,
      ...(promptOverride ? { promptOverride } : null),
    });
  }, [spawnSiblingWithOptions]);

  // A swipe-added child runs the parent's own agent/runner/effort/account
  // stack with no prompt, attached under the parent. The caller picks the
  // slug (nextChildSlug); it rides inside options like every other spawn.
  const spawnChildSession = useCallback(async (
    session: SessionRow,
    intent: ApiSpawnRequest,
  ) => {
    return spawnSiblingWithOptions(session, intent, session.id);
  }, [spawnSiblingWithOptions]);

  const fetchHandoffPrompt = useCallback(async (
    session: SessionRow,
    fidelity: ApiHandoffFidelity,
    message?: string,
  ) => {
    const cloudMode = activeConnectionMode();
    const handoff = cloudMode === "edge"
      ? cloudResultRecord(
          await sendActiveCloudSessionCommandWithResult({
            sessionID: session.id,
            kind: "handoff",
            payload: cloudCommandJSON({
              fidelity,
              ...(optionalText(message) ? { message: optionalText(message) } : null),
            }),
            commandID: nextCloudCommandID(session.id, "handoff-prompt"),
          }),
          "cloud handoff",
        )
      : await client.handoffPrompt(session.id, fidelity, optionalText(message));
    return cloudResultString(cloudCommandJSON(handoff), "prompt", "handoff");
  }, [client]);

  // an in-place handoff: the daemon retires the source, sends the handoff summary
  // to the replacement, and moves its children, tasks, waits and mailbox before replying.
  const handoffReplaceSession = useCallback(async (
    session: SessionRow,
    intent: ApiSpawnRequest,
    fidelity: ApiHandoffFidelity,
    message: string,
    targetMachine?: string,
  ) => {
    const handoffPrompt = await fetchHandoffPrompt(session, fidelity, message);
    const result = await respawnSession(session, {
      ...intent,
      resume: false,
      handoff: handoffPrompt,
      ...(targetMachine ? { targetMachine } : null),
    });
    return {
      sessionId: result.new_id,
    };
  }, [fetchHandoffPrompt, respawnSession]);

  const saveSpeechConfig = useCallback(async (config: TeamMachineSpeechConfig) => {
    const cloudMode = activeConnectionMode();
    setSpeechConfig(config);
    const saved = cloudMode === "edge"
      ? await sendActiveCloudMachineCommand({
          machineID: activeCloudBootstrapMachineID(),
          kind: "speech-config-save",
          payload: { config: cloudCommandJSON(config) },
          commandID: nextCloudCommandID(activeCloudBootstrapMachineID(), "speech-config-save"),
        }) as unknown as TeamMachineSpeechConfig
      : await client.saveSpeechConfig(config);
    setSpeechConfig(saved);
    return saved;
  }, [client, setSpeechConfig]);

  const appendFleetPolicy = useCallback(async (machineID: string, draft: import('./fleetPolicy').PolicyDraft) => {
    const { acknowledgePendingFleetPolicy, beginPendingFleetPolicy, dropPendingFleetPolicy } =
      await import('./fleetPolicy');
    beginPendingFleetPolicy(machineID, draft, Date.now());
    try {
      const result = activeConnectionMode() === "edge"
        ? cloudResultRecord(await sendActiveCloudMachineCommand({
          machineID,
          kind: "fleet-policy-append",
          payload: draft,
          commandID: nextCloudCommandID(machineID, "fleet-policy-append"),
        }), "fleet policy save")
        : await client.appendFleetPolicy(draft);
      if (result.id !== draft.id || typeof result.created_at_ms !== "number") {
        throw new Error("Policy save could not be confirmed.");
      }
      acknowledgePendingFleetPolicy(draft.id, result.created_at_ms);
    } catch (error) {
      dropPendingFleetPolicy(draft.id);
      throw error;
    }
  }, [client]);

  const transcribeVoice = useCallback(async (audio: Blob) => {
    if (activeConnectionMode() === "edge") {
      const body = new Uint8Array(await audio.arrayBuffer());
      const contentType = audio.type || "application/octet-stream";
      const result = await transcribeActiveCloudVoice({ body, contentType });
      return result.text;
    }
    const result = await client.transcribeVoice(audio);
    return result.text;
  }, [client]);

  const pauseSession = useCallback((sessionId: string, op: PauseOp): Promise<PauseResult> => changeSession(
    sessionId,
    { paused: op === "pause" },
    async () => {
      if (activeConnectionMode() !== "edge") return client.pauseSession(sessionId, op);
      return cloudResultRecord(
        await sendActiveCloudSessionCommandWithResult({
          sessionID: sessionId,
          kind: "pause",
          payload: { op },
          commandID: nextCloudCommandID(sessionId, `pause-${op}`),
        }),
        "cloud pause",
      ) as PauseResult;
    },
    (result) => ({ paused: result.paused }),
  ), [client]);

  // the harness's own interrupt key, as `tm session interrupt` sends it.
  const interruptSession = useCallback(async (sessionId: string) => {
    if (activeConnectionMode() === "edge") {
      await sendActiveCloudSessionCommandWithResult({
        sessionID: sessionId,
        kind: "interrupt",
        payload: {},
        commandID: nextCloudCommandID(sessionId, "interrupt"),
      });
      return;
    }
    await client.interruptSession(sessionId);
  }, [client]);

  const runChatControlsMutation = useCallback(
    (
      sessionId: string,
      input: { throttleMs?: number; restartPolicy?: RestartPolicy; finalUpdates?: boolean },
      edgeCommand: { kind: "throttle" | "session-settings"; payload: CloudCommandJSON; tag: string },
      change: Partial<ChatControls>,
    ) => changeSession(sessionId, { chat_controls: change }, async () => {
      if (activeConnectionMode() === "edge") {
        await sendActiveCloudSessionCommandWithResult({
          sessionID: sessionId,
          kind: edgeCommand.kind,
          payload: edgeCommand.payload,
          commandID: nextCloudCommandID(sessionId, edgeCommand.tag),
        });
        return;
      }
      let failure: Error | undefined;
      await observeMutation(
        zero.mutate.session.setChatControls({ id: sessionId, ...input }),
        (error) => {
          failure = new Error(error.message);
        },
      );
      if (failure) throw failure;
    }),
    [],
  );

  const setSessionThrottle = useCallback(async (sessionId: string, minutes: number) => {
    const throttleMs = minutes === 0 ? 0 : Math.round(minutes * 60_000);
    await runChatControlsMutation(
      sessionId,
      { throttleMs },
      {
        kind: "throttle",
        payload: throttleMs === 0 ? { off: true } : { interval_ms: throttleMs },
        tag: "throttle",
      },
      { throttle_ms: throttleMs, next_wake: false },
    );
  }, [runChatControlsMutation]);

  const setSessionRestartPolicy = useCallback(async (sessionId: string, policy: RestartPolicy) => {
    await runChatControlsMutation(
      sessionId,
      { restartPolicy: policy },
      {
        kind: "session-settings",
        payload: { restart_policy: policy },
        tag: "restart-policy",
      },
      { restart_policy: policy },
    );
  }, [runChatControlsMutation]);

  const setSessionFinalUpdates = useCallback(async (sessionId: string, on: boolean) => {
    await runChatControlsMutation(
      sessionId,
      { finalUpdates: on },
      {
        kind: "session-settings",
        payload: { final_updates: on },
        tag: "final-updates",
      },
      { final_updates: on },
    );
  }, [runChatControlsMutation]);

  const refreshAccountUsage = useCallback(async (account: { provider: string; account: string }) => {
    if (frozenDemo) return;
    if (activeConnectionMode() === "edge") {
      await refreshActiveCloudAccountUsage(account);
    } else {
      await client.refreshAccountUsage(account);
    }
  }, [client]);

  const fanOutAccountStatus = useCallback(
    async (
      machineIDs: readonly string[],
      provider: string,
      account: string,
      change: { paused?: boolean; disabledAgents?: readonly string[] },
    ) => {
      const issuedAtMs = Date.now();
      const body: ApiAccountStatusRequest = {
        provider,
        account,
        ...(change.paused !== undefined ? { status: change.paused ? "paused" : "unknown" } : {}),
        ...(change.disabledAgents !== undefined ? { disabled_agents: [...change.disabledAgents] } : {}),
        all: false,
        issued_at_ms: issuedAtMs,
      };
      const edge = activeConnectionMode() === "edge";
      const results = await Promise.allSettled(
        machineIDs.map((machineID) =>
          edge
            ? sendActiveCloudMachineCommand({
                machineID,
                kind: "account-status",
                payload: body,
                commandID: nextCloudCommandID(machineID, "account-status"),
              })
            : setAccountStatusWithReceipt({
                operationId: randomID(),
                machineId: machineID,
                provider,
                account,
                ...(change.paused !== undefined ? { paused: change.paused } : {}),
                ...(change.disabledAgents !== undefined ? { disabledAgents: [...change.disabledAgents] } : {}),
                issuedAtMs,
              }),
        ),
      );
      return machineIDs.flatMap((id, index) => {
        const result = results[index];
        if (result?.status !== "rejected") return [];
        const reason = result.reason instanceof Error ? result.reason.message : String(result.reason);
        return [{ id, reason }];
      });
    },
    [],
  );

  // a pause is each machine's own routing policy, so it goes to every machine
  // the way `tm account pause` fans out. answers each machine that missed it with
  // the reason it gave.
  const setAccountPaused = useCallback(
    (machineIDs: readonly string[], provider: string, account: string, paused: boolean) =>
      fanOutAccountStatus(machineIDs, provider, account, { paused }),
    [fanOutAccountStatus],
  );

  const setAccountDisabledAgents = useCallback(
    (machineIDs: readonly string[], provider: string, account: string, disabledAgents: readonly string[]) =>
      fanOutAccountStatus(machineIDs, provider, account, { disabledAgents }),
    [fanOutAccountStatus],
  );

  // runs the same `tm account add <provider> <account>` flow on the Mac you pick,
  // opening sign-in there and returning the live terminal session id.
  const startAccountAdd = useCallback(
    async (machineId: string, provider: string, account: string): Promise<string | undefined> => {
      const cleanProvider = provider.trim().toLowerCase();
      const cleanAccount = account.trim();
      if (!cleanProvider || !cleanAccount) throw new Error("Choose a provider and account name.");
      const safeSlug = `add-${cleanProvider}-${cleanAccount}`
        .toLowerCase()
        .replace(/[^a-z0-9-]+/g, "-")
        .replace(/^-+|-+$/g, "")
        .slice(0, 48);
      const payload = {
        slug: safeSlug || "add-account",
        command: ["tm", "account", "add", cleanProvider, cleanAccount],
        inline_mode: "terminal",
        inline_capture_provider_raw: false,
        cwd_implicit: true,
        explicit_machine: true,
      };
      if (activeConnectionMode() === "edge") {
        const result = await sendActiveCloudMachineCommand({
          machineID: machineId,
          kind: "spawn",
          payload,
          commandID: nextCloudCommandID(machineId, "spawn"),
        });
        if (result && typeof result === "object") {
          const rec = result as Record<string, unknown>;
          if (typeof rec.session_id === "string") return rec.session_id;
          if (typeof rec.id === "string") return rec.id;
        }
        return undefined;
      }
      const response = await client.spawnMachineCommand(machineId, payload);
      return response.payload?.session_id ?? response.payload?.id;
    },
    [client],
  );

  // a widget action runs where its values come from: the publisher's checkout
  // has the script, and the cloud reaches it by machine
  const runWidgetAction = useCallback(async (machineID: string, body: ApiWidgetActionBody) => {
    if (activeConnectionMode() === "edge") {
      await sendActiveCloudMachineCommand({
        machineID,
        kind: "plugin-action",
        payload: cloudCommandJSON(body),
        commandID: nextCloudCommandID(machineID, "plugin-action"),
      });
      return;
    }
    await client.runWidgetAction(body);
  }, [client]);

  const scanLocalServers = useCallback(async () => {
    const cloudMode = activeConnectionMode();
    if (cloudMode === "edge") {
      const machineID = activeCloudBootstrapMachineID();
      await sendActiveCloudMachineCommand({
        machineID,
        kind: "local-servers-scan",
        payload: {},
        commandID: nextCloudCommandID(machineID, "local-servers-scan"),
      });
      return;
    }
    await client.scanLocalServers();
  }, [client]);

  return {
    sendMessageToSession,
    sendToSession,
    sendReply,
    resendMessage,
    discardMessage,
    answerSession,
    stopSession,
    resolveClosedSessionParent,
    restartSession,
    resumeSession,
    detachSession,
    organizeSession,
    moveSessionToMachine,
    renameSession,
    respawnSession,
    updateSessionSettings,
    spawnSessionInTree,
    createLaunchWorktree,
    startWorkflow,
    getWorkflowRun,
    runWidgetAction,
    spawnSiblingSession,
    spawnChildSession,
    fetchHandoffPrompt,
    handoffReplaceSession,
    saveSpeechConfig,
    appendFleetPolicy,
    transcribeVoice,
    scanLocalServers,
    pauseSession,
    interruptSession,
    setSessionThrottle,
    setSessionRestartPolicy,
    setSessionFinalUpdates,
    refreshAccountUsage,
    setAccountPaused,
    setAccountDisabledAgents,
    startAccountAdd,
  };
}

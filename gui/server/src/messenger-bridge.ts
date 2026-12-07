import { daemonHomePath } from '../../../scripts/lib/daemon-home'
import { rename, watch, writeFile } from "node:fs/promises";
import { basename, dirname, join } from "node:path";

import {
  loadMessengerConfig,
  privateOwner,
  slackChannelAgent,
  type MessengerConfig,
  type MessengerAccountConfig,
} from "./messenger/config";
import { answerButtons, clientMessageId, inboxAnswerMessage, messengerPrompt, parseAnswerButton } from "./messenger/protocol";
import { MessengerStateStore, type OutboundReply } from "./messenger/state";
import { ActivityFollower, TeamMachineClient } from "./messenger/team-machine";
import { startSlack } from "./messenger/slack";
import { acknowledgeTelegramCallback, pollTelegram, postTelegramQuestion, postTelegram, telegramMessage, type TelegramMessage } from "./messenger/telegram";

type AccountRuntime = {
  account: MessengerAccountConfig;
  slack?: Awaited<ReturnType<typeof startSlack>>;
  ready: boolean;
  resolvedSessionId?: string;
  providerError?: string;
  inboundError?: string;
  outboundError?: string;
  inboxError?: string;
};

type AccountStatus = {
  error?: string;
  id: string;
  session: string;
  sessionId?: string;
  state: "connected" | "error";
  userName: string;
};

export async function runMessengerBridge() {
  const stateDir = process.env.TM_STATE_DIR;
  if (!stateDir) throw new Error("TM_STATE_DIR is required");
  const configPath = process.env.TM_MESSENGER_CONFIG || join(stateDir, "messenger.json");
  const statePath = process.env.TM_MESSENGER_STATE || join(stateDir, "messenger-state.json");
  const statusPath = process.env.TM_MESSENGER_STATUS || join(stateDir, "messenger-status.json");
  const daemonPid = Number(process.env.TM_DAEMON_PID);
  if (!Number.isSafeInteger(daemonPid) || daemonPid <= 0) {
    throw new Error("TM_DAEMON_PID is required");
  }
  if (process.ppid !== daemonPid) throw new Error("messenger daemon owner is not running");
  const stopping = new AbortController();
  const stop = () => stopping.abort();
  process.once("SIGINT", stop);
  process.once("SIGTERM", stop);
  const ownerWatch = setInterval(() => {
    if (process.ppid !== daemonPid) stop();
  }, 1000);
  const state = await MessengerStateStore.open(statePath);

  try {
    while (!stopping.signal.aborted) {
      let config: MessengerConfig | null;
      try {
        config = await loadMessengerConfig(configPath);
      } catch (error) {
        await writeStatus(statusPath, "error", [], errorText(error));
        await waitForConfigChange(configPath, stopping.signal);
        continue;
      }
      if (!config || config.accounts.length === 0) {
        await writeStatus(statusPath, "waiting_for_config", []);
        await waitForConfigChange(configPath, stopping.signal);
        continue;
      }

      const cycle = new AbortController();
      const abortCycle = () => cycle.abort();
      stopping.signal.addEventListener("abort", abortCycle, { once: true });
      const serveInfoPath = process.env.TM_SERVE_INFO || daemonHomePath(stateDir, 'serve.info');
      const run = runConfig(config, state, serveInfoPath, statusPath, cycle.signal);
      const changed = waitForConfigChange(configPath, stopping.signal).then(
        () => "changed" as const,
      );
      const outcome = await Promise.race([run.then(() => "stopped" as const), changed]);
      cycle.abort();
      await run;
      stopping.signal.removeEventListener("abort", abortCycle);
      if (outcome === "stopped" && !stopping.signal.aborted) {
        throw new Error("messenger configuration cycle stopped unexpectedly");
      }
    }
  } finally {
    clearInterval(ownerWatch);
    await state.flush();
    process.removeListener("SIGINT", stop);
    process.removeListener("SIGTERM", stop);
  }
}

async function runConfig(
  config: MessengerConfig,
  state: MessengerStateStore,
  serveInfoPath: string,
  statusPath: string,
  signal: AbortSignal,
) {
  const client = await TeamMachineClient.fromServeInfo(serveInfoPath);
  await state.migrateBindings(
    new Map(config.accounts.map((account) => [account.id, account.session])),
  );
  const accounts = new Map<string, AccountRuntime>();
  const statuses = new Map<string, AccountStatus>();
  const draining = new Set<string>();
  const sendingInbound = new Map<string, Promise<void>>();
  const telegramPolls: Promise<void>[] = [];
  const follower = new ActivityFollower(client, async (frame) => {
    if (frame.type === "activity.user_message" && frame.message_id) {
      await sendingInbound.get(frame.message_id);
    }
    const replies = state.handleFrame(frame);
    if (replies.length > 0) await state.flush();
    // provider sends can take time without blocking activity for other accounts.
    void drainReplies(replies, accounts, state, draining);
  });

  const connectSlack = async (runtime: AccountRuntime) => {
    const account = runtime.account;
    if (account.platform !== "slack" || runtime.slack) return;
    try {
      runtime.slack = await startSlack(account, state, async (route) => {
        await deliverInbound(client, runtime, route, state, sendingInbound);
        await drainReplies(state.pendingReplies(), accounts, state, draining);
      }, (text) => resolveInboxReply(client, state, account, text));
      runtime.ready = true;
      runtime.providerError = undefined;
    } catch {
      runtime.providerError = "Slack connection failed. Check the bot token, app-level token, and Socket Mode settings.";
    }
  };

  for (const account of config.accounts) {
    const runtime: AccountRuntime = { account, ready: false };
    accounts.set(account.id, runtime);
    if (account.platform === "slack") {
      await connectSlack(runtime);
      continue;
    }
    runtime.ready = true;
    telegramPolls.push(pollTelegram(account, signal, async (raw) => {
      const message = telegramMessage(raw, account);
      const replyToBot = String(raw.reply_to_message?.from?.id) === account.botToken.split(":", 1)[0];
      if (!message.isDM && !message.mention && !replyToBot) return;
      await handleInbound(runtime, accounts, raw, message, client, state, follower, sendingInbound, draining);
    }, async (callback) => {
      const answer = parseAnswerButton(callback.data);
      const authorId = String(callback.from.id);
      const messageId = `callback:${callback.id}`;
      const deliveryId = clientMessageId(account.id, messageId);
      if (answer) {
        await state.beginInbound({
          accountId: account.id,
          authorId,
          clientMessageId: deliveryId,
          createdAtMs: Date.now(),
          inboundText: answer,
          messageId,
          sessionReference: account.session,
          platform: "telegram",
          threadId: `telegram:${authorId}`,
        });
      }
      try {
        await acknowledgeTelegramCallback(account, callback.id);
      } catch {
        // a callback may expire before recovery; its answer is already durable.
      }
      if (!answer || !state.pendingInbound(deliveryId)) return;
      void deliverInbound(client, runtime, state.state.routes[deliveryId], state, sendingInbound)
        .then(() => drainReplies(state.pendingReplies(), accounts, state, draining));
    }, (error) => { runtime.providerError = error; }));
    try {
      runtime.resolvedSessionId = await client.resolveSession(account.id);
      statuses.set(account.id, {
        id: account.id,
        session: account.session,
        sessionId: runtime.resolvedSessionId,
        state: "connected",
        userName: account.userName,
      });
    } catch (error) {
      statuses.set(account.id, {
        error: errorText(error),
        id: account.id,
        session: account.session,
        state: "error",
        userName: account.userName,
      });
    }
  }

  updateFollower(follower, accounts, state);
  await writeStatus(statusPath, "running", [...statuses.values()]);
  await refreshBindings(client, accounts, statuses, follower, state, statusPath);
  await retryPendingInbound(client, accounts, state, sendingInbound);
  await drainReplies(state.pendingReplies(), accounts, state, draining);
  await publishPrivateInbox(client, accounts, state);

  let refreshing: Promise<void> | undefined;
  const refresh = setInterval(() => {
    if (refreshing) return;
    refreshing = Promise.all([...accounts.values()].map(connectSlack))
      .then(() => retryPendingInbound(client, accounts, state, sendingInbound))
      .then(() => drainReplies(state.pendingReplies(), accounts, state, draining))
      .then(() => publishPrivateInbox(client, accounts, state))
      .then(() => refreshBindings(client, accounts, statuses, follower, state, statusPath))
      .catch(() => console.error("[team-machine messenger] refresh failed"))
      .finally(() => {
        refreshing = undefined;
      });
  }, 30_000);
  try {
    await follower.run(signal);
  } finally {
    clearInterval(refresh);
    await refreshing;
    await Promise.allSettled(telegramPolls);
    await Promise.allSettled(sendingInbound.values());
    await Promise.allSettled(
      [...accounts.values()].flatMap((runtime) => [
        runtime.slack?.socket.disconnect(),
      ]),
    );
  }
}

async function handleInbound(
  runtime: AccountRuntime,
  accounts: Map<string, AccountRuntime>,
  raw: TelegramMessage,
  message: ReturnType<typeof telegramMessage>,
  client: TeamMachineClient,
  state: MessengerStateStore,
  follower: ActivityFollower,
  sendingInbound: Map<string, Promise<void>>,
  draining: Set<string>,
) {
  const account = runtime.account;
  if (account.platform !== "telegram") return;
  if (raw.from?.is_bot || String(raw.from?.id) === account.botToken.split(":", 1)[0]) return;
  if (!account.allowedChatIds.includes(String(raw.chat.id))) return;
  if (message.attachments) {
    await postTelegram(account, message.threadId, "This bridge currently accepts text messages only.");
    return;
  }
  const text = messengerPrompt(account, {
    authorName: message.authorName,
    authorUserName: message.authorUserName,
    id: message.id,
    isDM: message.isDM,
    text: message.text,
    threadId: message.threadId,
  });
  if (!text) return;

  const deliveryId = clientMessageId(account.id, message.id);
  const authorId = String(raw.from?.id);
  const answer = !state.state.routes[deliveryId] && privateOwner(account) === authorId && message.threadId === `telegram:${authorId}`
    ? await resolveInboxReply(client, state, account, message.text)
    : undefined;
  const shouldSend = await state.beginInbound({
    accountId: account.id,
    authorId,
    clientMessageId: deliveryId,
    createdAtMs: Date.now(),
    inboundText: answer ?? text,
    messageId: message.id,
    sessionReference: account.session,
    platform: "telegram",
    threadId: message.threadId,
  });
  if (!shouldSend && !state.pendingInbound(deliveryId)) return;
  const route = state.state.routes[deliveryId];
  if (!route) return;
  void deliverInbound(client, runtime, route, state, sendingInbound, message.threadId)
    .then(() => updateFollower(follower, accounts, state))
    .then(() => drainReplies(state.pendingReplies(), accounts, state, draining));
}

async function retryPendingInbound(
  client: TeamMachineClient,
  accounts: Map<string, AccountRuntime>,
  state: MessengerStateStore,
  sending: Map<string, Promise<void>>,
) {
  // an account with no live session gets one attempt per refresh, which lets the
  // daemon start an on-demand agent; a stopped binding costs one request per
  // refresh rather than one per queued message.
  const offlineAttempted = new Set<string>();
  for (const route of state.pendingInboundRoutes()) {
    const runtime = accounts.get(route.accountId);
    if (!runtime?.ready) continue;
    // a channel bound to its own agent gets its own attempt per refresh
    const target = `${route.accountId}:${route.sessionReference ?? ""}`;
    if (!runtime.resolvedSessionId || route.sessionReference !== runtime.account.session) {
      if (offlineAttempted.has(target)) continue;
      offlineAttempted.add(target);
    }
    await deliverInbound(client, runtime, route, state, sending);
  }
}

// the daemon's SendDelivery statuses that mean the message landed, is held as
// durable mail it will submit itself, or is durably queued on the fleet
// command for an offline owner to apply on reconnect (src/delivery.rs)
const TAKEN_DELIVERY_STATUSES = new Set([
  "delivered",
  "inserted",
  "queued_mid_turn",
  "already_delivered",
  "pending_startup",
  "pending_busy",
  "pending_question",
  "pending_human_attached",
  "pending_provider_limit",
  "pending_offline",
  "throttled",
]);

export function deliverInbound(
  client: TeamMachineClient,
  runtime: AccountRuntime,
  route: MessengerStateStore["state"]["routes"][string],
  state: MessengerStateStore,
  sending: Map<string, Promise<void>>,
  threadId?: string,
) {
  const existing = sending.get(route.clientMessageId);
  if (existing) return existing;
  const operation = (async () => {
    const configured =
      runtime.account.platform === "slack"
        ? slackChannelAgent(runtime.account, route.channelId)
        : runtime.account.session;
    if (route.sessionReference !== configured) {
      throw new Error("stored route binding no longer matches configured agent");
    }
    const delivery = await client.send(route);
    // an on-demand start is underway; the retry delivers once the agent is live.
    if (delivery.starting) {
      runtime.inboundError = "Waiting for the target agent to start";
      return;
    }
    // accept only a delivery the daemon took (injected or durably queued);
    // any refusal, including one this bridge does not know yet, stays pending
    if (!TAKEN_DELIVERY_STATUSES.has(delivery.status)) {
      throw new Error(delivery.reason || delivery.status);
    }
    if (!delivery.sessionId) throw new Error("daemon ingress returned no canonical target");
    // the account's own binding; a channel's agent is resolved per delivery
    if (configured === runtime.account.session) runtime.resolvedSessionId = delivery.sessionId;
    await state.bindInbound(route.clientMessageId, delivery.sessionId);
    await state.acceptInbound(route.clientMessageId, delivery.receipt);
    runtime.inboundError = undefined;
  })().catch(async (error) => {
    runtime.inboundError = `Incoming message queued for retry. ${errorText(error)}`;
    if (threadId && runtime.account.platform === "telegram") await postTelegram(runtime.account, threadId, "Team Machine is retrying delivery to the session.").catch(() => {});
  }).finally(() => { sending.delete(route.clientMessageId); });
  sending.set(route.clientMessageId, operation);
  return operation;
}

async function refreshBindings(
  client: TeamMachineClient,
  accounts: Map<string, AccountRuntime>,
  statuses: Map<string, AccountStatus>,
  follower: ActivityFollower,
  state: MessengerStateStore,
  statusPath: string,
) {
  for (const runtime of accounts.values()) {
    if (!runtime.ready) {
      if (runtime.providerError) statuses.set(runtime.account.id, {
        id: runtime.account.id, session: runtime.account.session, state: "error",
        userName: runtime.account.id, error: runtime.providerError,
      });
      continue;
    }
    try {
      runtime.resolvedSessionId = await client.resolveSession(runtime.account.id);
      const offlineSlack = runtime.slack && !runtime.slack.socket.isActive();
      statuses.set(runtime.account.id, {
        id: runtime.account.id,
        session: runtime.account.session,
        sessionId: runtime.resolvedSessionId,
        state: runtime.providerError || offlineSlack ? "error" : "connected",
        error: [runtime.providerError, offlineSlack && "Slack Socket Mode is reconnecting", runtime.inboundError, runtime.outboundError, runtime.inboxError].filter(Boolean).join("\n") || undefined,
        userName:
          runtime.account.platform === "telegram" ? runtime.account.userName : runtime.account.id,
      });
    } catch (error) {
      runtime.resolvedSessionId = undefined;
      statuses.set(runtime.account.id, {
        error: errorText(error),
        id: runtime.account.id,
        session: runtime.account.session,
        state: "error",
        userName:
          runtime.account.platform === "telegram" ? runtime.account.userName : runtime.account.id,
      });
    }
  }
  updateFollower(follower, accounts, state);
  await writeStatus(statusPath, "running", [...statuses.values()]);
}

function updateFollower(
  follower: ActivityFollower,
  accounts: Map<string, AccountRuntime>,
  state: MessengerStateStore,
) {
  const sessions = new Map<string, number>();
  let allResolved = true;
  for (const runtime of accounts.values()) {
    if (runtime.account.platform !== "telegram") continue;
    if (runtime.resolvedSessionId)
      sessions.set(runtime.resolvedSessionId, state.cursor(runtime.resolvedSessionId));
    else allResolved = false;
  }
  // an unresolved account may still own a stored cursor
  if (allResolved) state.retainCursors(new Set(sessions.keys()));
  follower.setSessions(sessions);
}

async function drainReplies(
  replies: OutboundReply[],
  accounts: Map<string, AccountRuntime>,
  state: MessengerStateStore,
  draining: Set<string>,
) {
  await Promise.all(
    replies.map(async (reply) => {
      if (draining.has(reply.clientMessageId)) return;
      const runtime = accounts.get(reply.accountId);
      if (!runtime?.ready) return;
      const route = state.state.routes[reply.clientMessageId];
      if (!route || route.sessionReference !== runtime.account.session) return;
      draining.add(reply.clientMessageId);
      try {
        if (runtime.account.platform === "slack") {
          if (!runtime.account.owner || route.authorId !== runtime.account.owner || !runtime.slack) return;
          await runtime.slack.postPrivate(reply.text, undefined, reply.threadId);
        } else {
          if (!runtime.account.allowedChatIds.includes(reply.threadId.split(":")[1])) return;
          await postTelegram(runtime.account, reply.threadId, reply.text, undefined, true);
        }
        await state.completeReply(reply.clientMessageId);
        runtime.outboundError = undefined;
      } catch {
        runtime.outboundError = "Reply queued for retry. Check that the bot can post in the chat.";
      } finally {
        draining.delete(reply.clientMessageId);
      }
    }),
  );
}

async function publishPrivateInbox(client: TeamMachineClient, accounts: Map<string, AccountRuntime>, state: MessengerStateStore) {
  for (const runtime of accounts.values()) {
    const account = runtime.account;
    const owner = privateOwner(account);
    if (!owner || !runtime.ready || !runtime.resolvedSessionId) continue;
    const inbox = await state.ensurePrivateInbox(privateInboxKey(account, owner));
    try {
      const items = await client.privateInbox(account.id, inbox.sinceMs);
      if (!items) {
        runtime.inboxError = undefined;
        continue;
      }
      const sent = new Set(inbox.sent);
      const present = new Set(items.map((item) => item.id));
      inbox.sent = inbox.sent.filter((id) => present.has(id));
      runtime.inboxError = undefined;
      for (const item of items) {
        if (sent.has(item.id)) continue;
        try {
          const buttons = answerButtons(item.id, item.options);
          const options = buttons.some((button) => button.label.length > 30)
            ? buttons.map((button) => button.label).join("\n")
            : "";
          const file = item.fileName ? await client.privateInboxFile(account.id, item.id) : null;
          const instruction = item.kind === "question" ?
            buttons.length ? "You can also reply with the option number or name." : "Start your reply with “Answer:”."
            : item.url || file ? "" : "Open this share in Team Machine.";
          const text = [item.title, item.body, item.url, options, instruction].filter(Boolean).join("\n\n");
          if (runtime.slack) {
            await runtime.slack.postPrivate(text, file && item.fileName ? { name: item.fileName, ...file } : undefined, undefined, buttons);
          } else if (account.platform === "telegram" && buttons.length > 0) {
            await postTelegramQuestion(account, owner, text, buttons);
          } else if (account.platform === "telegram") {
            await postTelegram(account, `telegram:${owner}`, text, file && item.fileName ? { name: item.fileName, ...file } : undefined, Boolean(file));
          }
          inbox.sent.push(item.id);
          await state.flush();
        } catch {
          runtime.inboxError = "A question or share is waiting for delivery. Check the bot's direct-message and file permissions.";
        }
      }
    } catch {
      runtime.inboxError = "Could not read questions and shares. Team Machine will retry.";
    }
  }
}

export async function resolveInboxReply(
  client: TeamMachineClient,
  state: MessengerStateStore,
  account: MessengerAccountConfig,
  text: string,
) {
  const owner = privateOwner(account);
  if (!owner) return;
  const inbox = state.state.privateInboxes[privateInboxKey(account, owner)];
  if (!inbox?.sent.length) return;
  const items = await client.privateInbox(account.id, inbox.sinceMs);
  if (!items) return;
  const question = items.findLast((item) => item.kind === "question" && inbox.sent.includes(item.id));
  if (!question) return;
  const reply = text.trim();
  if (question.options.length === 0) {
    const answer = /^answer:\s*(.+)/is.exec(reply)?.[1];
    if (answer) return inboxAnswerMessage(question.id, answer);
    return;
  }
  const index = /^\d+$/.test(reply) ? Number(reply) - 1 : -1;
  if (index >= 0 && index < question.options.length) return inboxAnswerMessage(question.id, index + 1);
  const label = reply.toLowerCase();
  const optionIndex = question.options.findIndex((option) => option.trim().toLowerCase() === label);
  if (optionIndex !== -1) return inboxAnswerMessage(question.id, optionIndex + 1);
}

function privateInboxKey(account: MessengerAccountConfig, owner: string) {
  return `${account.id}:${account.session}:${owner}`;
}

async function waitForConfigChange(path: string, signal: AbortSignal) {
  if (signal.aborted) return;
  try {
    for await (const event of watch(dirname(path), { signal })) {
      if (!event.filename || event.filename === basename(path)) return;
    }
  } catch (error) {
    if (!signal.aborted && (error as NodeJS.ErrnoException).name !== "AbortError") throw error;
  }
}

async function writeStatus(
  path: string,
  state: "error" | "running" | "waiting_for_config",
  accounts: AccountStatus[],
  error?: string,
) {
  const staged = `${path}.${process.pid}.tmp`;
  await writeFile(
    staged,
    `${JSON.stringify(
      {
        version: 1,
        pid: process.pid,
        state,
        updatedAtMs: Date.now(),
        accounts,
        ...(error ? { error } : {}),
      },
      null,
      2,
    )}\n`,
    { mode: 0o600 },
  );
  await rename(staged, path);
}

function errorText(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

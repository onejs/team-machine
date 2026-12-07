import { mkdir, open, readFile, rename } from "node:fs/promises";
import { dirname } from "node:path";

import { visibleReply } from "./protocol";

const COMPLETED_TTL_MS = 7 * 24 * 60 * 60 * 1000;
const ACTIVE_TTL_MS = 24 * 60 * 60 * 1000;
const MAX_ROUTES = 5_000;

export type MessengerRoute = {
  accountId: string;
  clientMessageId: string;
  createdAtMs: number;
  acceptedAtMs?: number;
  inboundText: string;
  messageId: string;
  outboundText?: string;
  repliedAtMs?: number;
  sessionId?: string;
  sessionReference?: string;
  platform?: "telegram" | "slack";
  authorTeamId?: string;
  authorId?: string;
  channelId?: string;
  status: "pending" | "accepted" | "completed";
  threadId: string;
  turnId?: string;
};

export type MessengerState = {
  cursors: Record<string, number>;
  routes: Record<string, MessengerRoute>;
  privateInboxes: Record<string, { sinceMs: number; sent: string[] }>;
  version: 1;
};

export type ActivityFrame = {
  is_streaming?: boolean;
  message_id?: string | null;
  seq?: number;
  session_id?: string;
  text?: string;
  turn_id?: string | null;
  type?: string;
};

export type OutboundReply = {
  accountId: string;
  clientMessageId: string;
  text: string;
  threadId: string;
};

export class MessengerStateStore {
  readonly state: MessengerState;
  private flushTimer?: ReturnType<typeof setTimeout>;
  private activeTurns = new Map<string, string>();
  private pendingTurnRoutes = new Map<string, string>();
  private persist = Promise.resolve();

  private constructor(
    private readonly path: string,
    state: MessengerState,
  ) {
    this.state = state;
  }

  static async open(path: string) {
    let state: MessengerState = { version: 1, cursors: {}, routes: {}, privateInboxes: {} };
    try {
      const parsed = JSON.parse(await readFile(path, "utf8")) as unknown;
      state = parseState(parsed);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    }
    const store = new MessengerStateStore(path, state);
    store.prune(Date.now());
    await store.flush();
    return store;
  }

  async beginInbound(route: Omit<MessengerRoute, "status">) {
    const existing = this.state.routes[route.clientMessageId];
    if (existing) {
      await this.flush();
      return existing.status === "pending";
    }
    if (this.pendingInboundRoutes().length >= MAX_ROUTES)
      throw new Error("messenger pending queue is full");
    this.state.routes[route.clientMessageId] = { ...route, status: "pending" };
    this.prune(Date.now());
    await this.flush();
    return true;
  }

  async acceptInbound(clientMessageId: string, receipt?: string) {
    const route = this.state.routes[clientMessageId];
    if (!route || route.status === "completed") return;
    if (route.status !== "accepted") route.acceptedAtMs = Date.now();
    route.status = "accepted";
    if (receipt) route.outboundText = receipt;
    await this.flush();
  }

  async bindInbound(clientMessageId: string, sessionId: string) {
    const route = this.state.routes[clientMessageId];
    if (!route || route.status !== "pending") throw new Error("route is not pending");
    route.sessionId = sessionId;
    await this.flush();
  }

  async migrateBindings(references: Map<string, string>) {
    for (const route of Object.values(this.state.routes)) {
      if (route.status !== "completed" && !route.sessionReference) route.sessionReference = references.get(route.accountId);
    }
    await this.flush();
  }

  async rejectInbound(clientMessageId: string) {
    const route = this.state.routes[clientMessageId];
    if (!route) return;
    route.status = "completed";
    await this.flush();
  }

  pendingInbound(clientMessageId: string) {
    return this.state.routes[clientMessageId]?.status === "pending";
  }

  pendingInboundRoutes() {
    return Object.values(this.state.routes).filter((route) => route.status === "pending");
  }

  async ensurePrivateInbox(key: string) {
    const existing = this.state.privateInboxes[key];
    if (existing) return existing;
    const inbox = { sinceMs: Date.now(), sent: [] as string[] };
    this.state.privateInboxes[key] = inbox;
    await this.flush();
    return inbox;
  }

  cursor(sessionId: string) {
    return this.state.cursors[sessionId] ?? 0;
  }

  retainCursors(sessionIds: Set<string>) {
    const before = Object.keys(this.state.cursors).length;
    this.state.cursors = Object.fromEntries(
      Object.entries(this.state.cursors).filter(([sessionId]) => sessionIds.has(sessionId)),
    );
    if (Object.keys(this.state.cursors).length !== before) this.scheduleFlush();
  }

  handleFrame(frame: ActivityFrame): OutboundReply[] {
    const sessionId = frame.session_id;
    if (!sessionId) return [];
    let outbound: OutboundReply | undefined;
    if (typeof frame.seq === "number" && Number.isSafeInteger(frame.seq) && frame.seq >= 0) {
      this.state.cursors[sessionId] = Math.max(this.cursor(sessionId), frame.seq);
    }

    if (frame.type === "turn.start" && frame.turn_id) {
      this.activeTurns.set(sessionId, frame.turn_id);
      const clientId = this.pendingTurnRoutes.get(sessionId);
      const route = clientId ? this.state.routes[clientId] : undefined;
      if (route && route.platform !== "slack" && route.status === "accepted")
        route.turnId = frame.turn_id;
      this.pendingTurnRoutes.delete(sessionId);
    } else if (frame.type === "activity.user_message" && frame.message_id) {
      const route = this.state.routes[frame.message_id];
      if (route && route.platform !== "slack" && route.status === "accepted") {
        route.sessionId = sessionId;
        const turnId = frame.turn_id || this.activeTurns.get(sessionId);
        if (turnId) route.turnId = turnId;
        else this.pendingTurnRoutes.set(sessionId, route.clientMessageId);
      }
    } else if (frame.type === "activity.assistant_message" && !frame.is_streaming && frame.text) {
      const turnId = frame.turn_id || this.activeTurns.get(sessionId);
      const reply = visibleReply(frame.text);
      if (turnId && reply) {
        const route = Object.values(this.state.routes).find(
          (item) =>
            item.sessionId === sessionId &&
            item.turnId === turnId &&
            item.status === "accepted" &&
            item.platform !== "slack" &&
            item.outboundText === undefined,
        );
        if (route) {
          route.outboundText = reply;
          outbound = {
            accountId: route.accountId,
            clientMessageId: route.clientMessageId,
            text: reply,
            threadId: route.threadId,
          };
        }
      }
    } else if (frame.type === "turn.end" && frame.turn_id) {
      for (const route of Object.values(this.state.routes)) {
        if (
          route.sessionId === sessionId &&
          route.turnId === frame.turn_id &&
          !route.outboundText
        ) {
          route.status = "completed";
        }
      }
      if (this.activeTurns.get(sessionId) === frame.turn_id) this.activeTurns.delete(sessionId);
    }
    this.scheduleFlush();
    return outbound ? [outbound] : [];
  }

  pendingReplies() {
    return Object.values(this.state.routes)
      .filter(
        (route) => route.status === "accepted" && route.outboundText,
      )
      .map((route) => ({
        accountId: route.accountId,
        clientMessageId: route.clientMessageId,
        text: route.outboundText!,
        threadId: route.threadId,
      }));
  }

  async completeReply(clientMessageId: string) {
    const route = this.state.routes[clientMessageId];
    if (!route) return;
    route.status = "completed";
    route.repliedAtMs = Date.now();
    await this.flush();
  }

  async flush() {
    if (this.flushTimer) clearTimeout(this.flushTimer);
    this.flushTimer = undefined;
    const snapshot = `${JSON.stringify(this.state, null, 2)}\n`;
    const persistSnapshot = async () => {
      await mkdir(dirname(this.path), { recursive: true });
      const staged = `${this.path}.${process.pid}.tmp`;
      const file = await open(staged, "w", 0o600);
      try {
        await file.writeFile(snapshot);
        await file.chmod(0o600);
        await file.sync();
      } finally {
        await file.close();
      }
      await rename(staged, this.path);
      const directory = await open(dirname(this.path), "r");
      try {
        await directory.sync();
      } finally {
        await directory.close();
      }
    };
    // each caller observes its own write failure; a later retry writes a fresh snapshot.
    const write = this.persist.then(persistSnapshot, persistSnapshot);
    this.persist = write;
    await write;
  }

  private scheduleFlush() {
    if (this.flushTimer) return;
    this.flushTimer = setTimeout(() => {
      this.flush().catch((error) =>
        console.error("[team-machine messenger] persist state:", error),
      );
    }, 100);
  }

  private prune(now: number) {
    const routes = Object.values(this.state.routes)
      .filter(
        (route) =>
          route.status === "pending" ||
          (route.status === "accepted" && route.outboundText !== undefined) ||
          (route.platform === "slack" && route.status === "accepted"
            ? now - (route.acceptedAtMs ?? route.createdAtMs) <= COMPLETED_TTL_MS
            : route.status === "completed"
              ? now - route.createdAtMs <= COMPLETED_TTL_MS
              : now - (route.acceptedAtMs ?? route.createdAtMs) <= ACTIVE_TTL_MS),
      )
      .sort(
        (left, right) =>
          (right.acceptedAtMs ?? right.createdAtMs) - (left.acceptedAtMs ?? left.createdAtMs),
      );
    const awaitingDelivery = (route: MessengerRoute) => route.status === "pending" ||
      (route.status === "accepted" && route.outboundText !== undefined);
    const retained = [
      ...routes.filter(awaitingDelivery),
      ...routes.filter((route) => !awaitingDelivery(route)).slice(0, MAX_ROUTES),
    ];
    this.state.routes = Object.fromEntries(retained.map((route) => [route.clientMessageId, route]));
  }
}

function parseState(value: unknown): MessengerState {
  if (
    !isRecord(value) ||
    value.version !== 1 ||
    !isRecord(value.cursors) ||
    !isRecord(value.routes)
  ) {
    throw new Error("invalid messenger state");
  }
  const cursors: Record<string, number> = {};
  for (const [session, cursor] of Object.entries(value.cursors)) {
    if (!Number.isSafeInteger(cursor) || (cursor as number) < 0)
      throw new Error("invalid messenger cursor");
    cursors[session] = cursor as number;
  }
  const routes: Record<string, MessengerRoute> = {};
  for (const [id, raw] of Object.entries(value.routes)) {
    if (!isRecord(raw) || raw.clientMessageId !== id) throw new Error("invalid messenger route");
    if (
      typeof raw.accountId !== "string" ||
      typeof raw.createdAtMs !== "number" ||
      (raw.acceptedAtMs !== undefined &&
        (typeof raw.acceptedAtMs !== "number" ||
          !Number.isSafeInteger(raw.acceptedAtMs) ||
          raw.acceptedAtMs < 0)) ||
      typeof raw.inboundText !== "string" ||
      typeof raw.messageId !== "string" ||
      (raw.sessionId !== undefined && typeof raw.sessionId !== "string") ||
      (raw.sessionReference !== undefined && typeof raw.sessionReference !== "string") ||
      typeof raw.threadId !== "string" ||
      !["pending", "accepted", "completed"].includes(String(raw.status))
    ) {
      throw new Error("invalid messenger route");
    }
    routes[id] = raw as MessengerRoute;
  }
  const privateInboxes: MessengerState["privateInboxes"] = {};
  if (value.privateInboxes !== undefined) {
    if (!isRecord(value.privateInboxes)) throw new Error("invalid private inbox receipts");
    for (const [key, raw] of Object.entries(value.privateInboxes)) {
      if (!isRecord(raw) || typeof raw.sinceMs !== "number" || !Number.isSafeInteger(raw.sinceMs) || !Array.isArray(raw.sent) || !raw.sent.every((id) => typeof id === "string")) {
        throw new Error("invalid private inbox delivery state");
      }
      privateInboxes[key] = { sinceMs: raw.sinceMs, sent: raw.sent };
    }
  }
  return { version: 1, cursors, routes, privateInboxes };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

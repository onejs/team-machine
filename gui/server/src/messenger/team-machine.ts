import { readFile } from "node:fs/promises";

import type { ActivityFrame, MessengerRoute } from "./state";

type ServeInfo = { addr: string };
type SessionView = { id?: string };
export type ChannelRoutes = { scripted: boolean; targets: { session: string; sessionId?: string }[] };
export type RecentMessage = { author: string; text: string; secondsBefore: number };
export type ChannelMessage = {
  channel: string;
  thread: string;
  author: string;
  text: string;
  files: string[];
  mentionsBot: boolean;
  recent: RecentMessage[];
};
type SendDelivery = { reason?: string; status: string; sessionId?: string; starting?: boolean; receipt?: string };

export type PrivateInboxItem = {
  id: string;
  kind: "question" | "share";
  title: string;
  body: string;
  url?: string;
  fileName?: string;
  options: string[];
};

async function daemonError(response: Response, description: string) {
  const body = await response.json().catch(() => null);
  return new Error(body && typeof body === "object" && "error" in body && typeof body.error === "string" ? body.error : `${description} (${response.status})`);
}

export class TeamMachineClient {
  private constructor(
    private readonly origin: string,
    private readonly token: string,
  ) {}

  static async fromServeInfo(path: string, token = process.env.TM_MESSENGER_TOKEN) {
    if (!token) throw new Error("TM_MESSENGER_TOKEN is required");
    const info = JSON.parse(await readFile(path, "utf8")) as ServeInfo;
    const address = new URL(`http://${info.addr}`);
    address.hostname = "127.0.0.1";
    return new TeamMachineClient(address.origin, token);
  }

  async resolveSession(accountId: string) {
    const response = await fetch(
      `${this.origin}/api/messenger/accounts/${encodeURIComponent(accountId)}/binding`,
      {
        headers: this.headers(),
        signal: AbortSignal.timeout(10_000),
      },
    );
    if (!response.ok) throw await daemonError(response, "Messenger target unavailable");
    const view = (await response.json()) as SessionView;
    if (!view.id) throw new Error("messenger binding returned no canonical id");
    return view.id;
  }

  // the sessions `channels/<account>.ts` lets this account's messages reach
  async channelRoutes(accountId: string) {
    const response = await fetch(`${this.origin}/api/messenger/accounts/${encodeURIComponent(accountId)}/routes`, {
      headers: this.headers(), signal: AbortSignal.timeout(10_000),
    });
    if (!response.ok) throw await daemonError(response, "Channel routes unavailable");
    return await response.json() as ChannelRoutes;
  }

  // null when nobody hears it
  async chooseRoute(accountId: string, messageId: string, message: ChannelMessage) {
    const response = await fetch(`${this.origin}/api/messenger/accounts/${encodeURIComponent(accountId)}/routes`, {
      method: "POST",
      headers: { ...this.headers(), "content-type": "application/json" },
      body: JSON.stringify({ messageId, message }),
      // longer than the daemon gives a channel's own function
      signal: AbortSignal.timeout(20_000),
    });
    if (!response.ok) throw await daemonError(response, "Channel route unavailable");
    return (await response.json() as { session: string | null }).session;
  }

  async send(route: MessengerRoute) {
    const response = await fetch(
      `${this.origin}/api/messenger/accounts/${encodeURIComponent(route.accountId)}/inbound`,
      {
        method: "POST",
        headers: { ...this.headers(), "content-type": "application/json" },
        body: JSON.stringify({ route }),
        signal: AbortSignal.timeout(route.files?.length ? 300_000 : 10_000),
      },
    );
    if (!response.ok) throw await daemonError(response, "Team Machine rejected the message");
    return (await response.json()) as SendDelivery;
  }

  async privateInbox(id: string, sinceMs: number) {
    const response = await fetch(`${this.origin}/api/messenger/accounts/${encodeURIComponent(id)}/inbox?since_ms=${sinceMs}`, {
      headers: this.headers(), signal: AbortSignal.timeout(10_000),
    });
    if (response.status === 404) return null;
    if (!response.ok) throw await daemonError(response, "Private chat inbox unavailable");
    return await response.json() as PrivateInboxItem[];
  }

  async privateInboxFile(id: string, item: string) {
    const response = await fetch(`${this.origin}/api/messenger/accounts/${encodeURIComponent(id)}/inbox-file/${encodeURIComponent(item)}`, {
      headers: this.headers(), signal: AbortSignal.timeout(15_000),
    });
    if (response.status === 404) return null;
    if (!response.ok) throw await daemonError(response, "Shared file unavailable");
    return { bytes: await response.arrayBuffer(), mimeType: response.headers.get("content-type") || undefined };
  }

  activityUrl() {
    const url = new URL(this.origin);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    url.pathname = "/ws";
    if (this.token) url.searchParams.set("token", this.token);
    return url.toString();
  }

  private headers(): Record<string, string> {
    return this.token ? { authorization: `Bearer ${this.token}` } : {};
  }
}

export class ActivityFollower {
  private sessionCursors = new Map<string, number>();
  private socket?: WebSocket;

  constructor(
    private readonly client: TeamMachineClient,
    private readonly onFrame: (frame: ActivityFrame) => Promise<void>,
  ) {}

  setSessions(sessions: Iterable<[string, number]>) {
    const next = new Map(sessions);
    let bindingsChanged = this.sessionCursors.size !== next.size;
    if (!bindingsChanged) {
      for (const session of this.sessionCursors.keys()) {
        if (!next.has(session)) {
          bindingsChanged = true;
          break;
        }
      }
    }
    this.sessionCursors = next;
    if (bindingsChanged) this.socket?.close(1000, "bindings changed");
  }

  async run(signal: AbortSignal) {
    let retryMs = 250;
    while (!signal.aborted) {
      if (this.sessionCursors.size === 0) {
        await delay(1_000, signal);
        continue;
      }
      try {
        await this.connectOnce(signal);
        retryMs = 250;
      } catch (error) {
        if (signal.aborted) break;
        console.error("[team-machine messenger] activity stream:", error);
      }
      await delay(retryMs, signal);
      retryMs = Math.min(retryMs * 2, 30_000);
    }
  }

  private connectOnce(signal: AbortSignal) {
    return new Promise<void>((resolve, reject) => {
      const socket = new WebSocket(this.client.activityUrl());
      this.socket = socket;
      let processing = Promise.resolve();
      const close = () => socket.close(1000, "messenger stopping");
      signal.addEventListener("abort", close, { once: true });
      socket.addEventListener("open", () => {
        for (const [session, sinceSeq] of this.sessionCursors) {
          socket.send(
            JSON.stringify({
              op: "subscribe",
              session,
              with_transcript: false,
              summary_only: false,
              since_seq: sinceSeq,
            }),
          );
        }
      });
      socket.addEventListener("message", (event) => {
        processing = processing
          .then(async () => {
            const data =
              typeof event.data === "string" ? event.data : await new Response(event.data).text();
            const frame = JSON.parse(data) as ActivityFrame;
            // the activity socket also carries frames for sessions nobody here follows
            if (!frame.session_id || !this.sessionCursors.has(frame.session_id)) return;
            await this.onFrame(frame);
            if (
              typeof frame.seq === "number" &&
              Number.isSafeInteger(frame.seq) &&
              frame.seq >= 0
            ) {
              this.sessionCursors.set(
                frame.session_id,
                Math.max(this.sessionCursors.get(frame.session_id) || 0, frame.seq),
              );
            }
          })
          .catch((error) => console.error("[team-machine messenger] activity frame:", error));
      });
      socket.addEventListener("error", () => reject(new Error("websocket connection failed")), {
        once: true,
      });
      socket.addEventListener(
        "close",
        () => {
          signal.removeEventListener("abort", close);
          if (this.socket === socket) this.socket = undefined;
          processing.finally(resolve);
        },
        { once: true },
      );
    });
  }
}

function delay(ms: number, signal: AbortSignal) {
  if (signal.aborted) return Promise.resolve();
  return new Promise<void>((resolve) => {
    const finish = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      resolve();
    };
    const timer = setTimeout(finish, ms);
    signal.addEventListener("abort", finish, { once: true });
  });
}

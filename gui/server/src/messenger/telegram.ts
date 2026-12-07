import { setTimeout } from "node:timers/promises";
import { privateOwner, type TelegramAccountConfig } from "./config";
import type { AnswerButton } from "./protocol";

type TelegramUser = { id: number; is_bot?: boolean; first_name?: string; last_name?: string; username?: string };
type TelegramEntity = { type: string; offset: number; length: number; url?: string; language?: string; user?: TelegramUser };
export type TelegramMessage = {
  message_id: number;
  message_thread_id?: number;
  chat: { id: number; type: string };
  from?: TelegramUser;
  reply_to_message?: { from?: TelegramUser };
  text?: string;
  caption?: string;
  entities?: TelegramEntity[];
  caption_entities?: TelegramEntity[];
  photo?: unknown[];
  video?: unknown;
  audio?: unknown;
  voice?: unknown;
  document?: unknown;
  video_note?: unknown;
};
export type TelegramCallbackQuery = { id: string; from: TelegramUser; data?: string; message?: TelegramMessage };

type PolledTelegramMessage = TelegramMessage;

export function telegramApiBase() {
  const override = process.env.TM_TELEGRAM_API_BASE;
  if (!override) return "https://api.telegram.org";
  const url = new URL(override);
  if (!['http:', 'https:'].includes(url.protocol) || !['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)) {
    throw new Error("TM_TELEGRAM_API_BASE must use HTTP or HTTPS on loopback");
  }
  return override.replace(/\/+$/, "");
}

export async function pollTelegram(
  account: TelegramAccountConfig,
  signal: AbortSignal,
  onMessage: (message: PolledTelegramMessage) => Promise<void>,
  onCallback: (callback: TelegramCallbackQuery) => Promise<void>,
  onError: (error?: string) => void,
) {
  const endpoint = `${telegramApiBase()}/bot${account.botToken}/getUpdates`;
  let offset: number | undefined;
  let delay = 1000;
  while (!signal.aborted) {
    try {
      const response = await fetch(endpoint, {
        method: "POST",
        signal: AbortSignal.any([signal, AbortSignal.timeout(35_000)]),
        redirect: "error",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ offset, timeout: 25, allowed_updates: ["message", "callback_query"] }),
      });
      if (response.status === 409) {
        throw new Error("Telegram bot updates are in use. Disconnect the bot from the other client or remove its webhook.");
      }
      if (!response.ok) throw new Error(`Telegram polling failed (HTTP ${response.status})`);
      const body = await response.json() as {
        ok: boolean;
        result?: { update_id: number; message?: PolledTelegramMessage; callback_query?: TelegramCallbackQuery }[];
      };
      if (!body.ok || !Array.isArray(body.result)) throw new Error("Telegram did not return an update list");
      for (const update of body.result) {
        if (!Number.isSafeInteger(update.update_id)) throw new Error("Telegram returned an invalid update ID");
        const message = update.message;
        if (message?.from && !message.from.is_bot &&
          account.allowedUserIds.includes(String(message.from.id)) &&
          account.allowedChatIds.includes(String(message.chat.id))) {
          await onMessage(message);
        }
        const callback = update.callback_query;
        const owner = privateOwner(account);
        if (callback && owner && !callback.from.is_bot && String(callback.from.id) === owner &&
          callback.message?.chat.type === "private" && String(callback.message.chat.id) === owner) {
          await onCallback(callback);
        }
        offset = update.update_id + 1;
      }
      onError();
      delay = 1000;
    } catch (error) {
      if (signal.aborted) break;
      const detail = error instanceof Error ? error.message.replaceAll(account.botToken, "[redacted]") : "Telegram polling failed";
      onError(detail);
      await setTimeout(delay, undefined, { signal }).catch(() => {});
      delay = Math.min(delay * 2, 30_000);
    }
  }
}

export function postTelegramQuestion(account: TelegramAccountConfig, owner: string, text: string, buttons: AnswerButton[]) {
  return telegramRequest(account, "sendMessage", {
    chat_id: owner,
    text: text.slice(0, 4096).toWellFormed(),
    reply_markup: { inline_keyboard: buttons.map((button) => [{ text: button.label, callback_data: button.value }]) },
  });
}

export function acknowledgeTelegramCallback(account: TelegramAccountConfig, callbackId: string) {
  return telegramRequest(account, "answerCallbackQuery", { callback_query_id: callbackId });
}

async function telegramRequest(account: TelegramAccountConfig, method: string, body: object) {
  const response = await fetch(`${telegramApiBase()}/bot${account.botToken}/${method}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
    redirect: "error",
    signal: AbortSignal.timeout(10_000),
  });
  if (!response.ok || !(await response.json() as { ok: boolean }).ok) {
    throw new Error(`Telegram ${method} failed (HTTP ${response.status})`);
  }
}

export function telegramMessage(raw: TelegramMessage, account: TelegramAccountConfig) {
  const user = raw.from!;
  const plain = raw.text ?? raw.caption ?? "";
  const entities = raw.entities ?? raw.caption_entities ?? [];
  const mention = entities.some((entity) => entity.type === "text_mention" && String(entity.user?.id) === account.botToken.split(":", 1)[0]) ||
    new RegExp(`@${account.userName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![\\w-])`, "i").test(plain);
  let text = plain;
  for (const entity of [...entities].sort((a, b) => b.offset - a.offset || a.length - b.length)) {
    const value = text.slice(entity.offset, entity.offset + entity.length);
    const replacement = entity.type === "bold" ? `**${value}**` : entity.type === "italic" ? `*${value}*` :
      entity.type === "code" ? `\`${value}\`` : entity.type === "pre" ? `\`\`\`${entity.language ?? ""}\n${value}\n\`\`\`` :
      entity.type === "strikethrough" ? `~~${value}~~` : entity.type === "text_link" && entity.url ? `[${value.replace(/([\[\]()\\])/g, "\\$1")}](${entity.url})` : value;
    text = text.slice(0, entity.offset) + replacement + text.slice(entity.offset + entity.length);
  }
  const chatId = String(raw.chat.id);
  return {
    id: `${chatId}:${raw.message_id}`,
    threadId: `telegram:${chatId}${raw.message_thread_id === undefined ? "" : `:${raw.message_thread_id}`}`,
    isDM: !chatId.startsWith("-"), mention, text,
    authorName: [user.first_name, user.last_name].filter(Boolean).join(" ") || user.username || String(user.id),
    authorUserName: user.username || user.first_name || String(user.id),
    attachments: Boolean(raw.photo?.length || raw.video || raw.audio || raw.voice || raw.document || raw.video_note),
  };
}

function escapeHtml(value: string) {
  return value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}

function escapeAttr(value: string) {
  return escapeHtml(value).replaceAll('"', "&quot;").replaceAll("'", "&#39;").replaceAll("`", "&#96;");
}

function safeUrl(value: string | undefined) {
  const trimmed = (value ?? "").trim();
  return /^(https?:|mailto:|\/|#|\.|[\w./-]+$)/i.test(trimmed) ? trimmed : "";
}

function telegramHtml(text: string) {
  if (!text) return "";
  return Bun.markdown
    .render(text, {
      heading: (children) => `<b>${children}</b>\n`,
      paragraph: (children) => `${children}\n\n`,
      blockquote: (children) => `<blockquote>${children.trim()}</blockquote>\n`,
      code: (children) => `<pre><code>${escapeHtml(children.replace(/\n$/, ""))}</code></pre>\n`,
      codespan: (children) => `<code>${escapeHtml(children)}</code>`,
      strong: (children) => `<strong>${children}</strong>`,
      emphasis: (children) => `<em>${children}</em>`,
      strikethrough: (children) => `<s>${children}</s>`,
      list: (children) => children,
      listItem: (children) => `• ${children.trim()}\n`,
      link: (children, { href }) => {
        const url = safeUrl(href);
        return url ? `<a href="${escapeAttr(url)}">${children}</a>` : children;
      },
      image: () => "",
      hr: () => "\n",
      html: (raw) => escapeHtml(raw),
      table: (children) => `${children}\n`,
      thead: (children) => children,
      tbody: (children) => children,
      tr: (children) => `${children}\n`,
      th: (children) => `${children}  `,
      td: (children) => `${children}  `,
      text: (raw) => escapeHtml(raw),
    })
    .trim();
}

export async function postTelegram(account: TelegramAccountConfig, threadId: string, text: string, file?: { name: string; bytes: ArrayBuffer; mimeType?: string }, markdown = false) {
  const [platform, chatId, topic, extra] = threadId.split(":");
  if (platform !== "telegram" || !chatId || extra || !/^-?\d+$/.test(chatId) || (topic && !/^\d+$/.test(topic))) throw new Error("Invalid Telegram thread");
  const params = { chat_id: chatId, ...(topic ? { message_thread_id: Number(topic) } : {}) };
  const limit = file ? 1024 : 4096;
  const plain = (text.length > limit ? `${text.slice(0, limit - 1)}…` : text).toWellFormed();
  const formatted = markdown ? telegramHtml(text).toWellFormed() : undefined;
  const send = async (content: string, html: boolean) => {
    const body = file ? new FormData() : JSON.stringify({ ...params, text: content, ...(html ? { parse_mode: "HTML" } : {}) });
    if (body instanceof FormData && file) {
      body.set("chat_id", chatId);
      if (topic) body.set("message_thread_id", topic);
      body.set("caption", content);
      if (html) body.set("parse_mode", "HTML");
      body.set("document", new Blob([file.bytes], { type: file.mimeType ?? "application/octet-stream" }), file.name);
    }
    const method = file ? "sendDocument" : "sendMessage";
    const response = await fetch(`${telegramApiBase()}/bot${account.botToken}/${method}`, {
      method: "POST", body, ...(typeof body === "string" ? { headers: { "content-type": "application/json" } } : {}),
      redirect: "error", signal: AbortSignal.timeout(30_000),
    });
    const result = await response.json() as { ok: boolean; description?: string };
    if (response.ok && result.ok) return true;
    if (html && response.status === 400 && /can't parse entities/i.test(result.description ?? "")) return false;
    throw new Error(`Telegram ${method} failed (HTTP ${response.status})`);
  };
  if (formatted && formatted.length <= limit && await send(formatted, true)) return;
  await send(plain, false);
}

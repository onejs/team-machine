import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import type { EncryptedColumnCodec, PushMutation } from "limesync/encryption";

import type { CloudCommandRow } from "../zeroSchema";
import {
  isTaskWriteMutation,
  TaskDeliveryError,
  parseCloudCommandAcknowledgement,
  parseCloudCommandAcknowledgementReference,
  parseCloudCommandStoredEnvelope,
  parseCloudCommandStoredAcknowledgement,
  parseCloudCommandEnvelope,
  parseCloudCommandReference,
  parseCloudCommandResultEnvelope,
  parseCloudCommandResultReference,
  type CloudCommandAcknowledgementV1,
  type CloudCommandAcknowledgementReferenceV1,
  type CloudCommandEnvelopeV1,
  type CloudCommandReferenceV1,
  type CloudCommandResultEnvelopeV1,
  type CloudCommandResultReferenceV1,
} from "./controlProtocol";

export type CommandBodyKind = "command" | "result";

// malformed or oversized bodies cannot succeed on retry.
export class CommandBodyRejectedError extends Error {}
export type HydratedCloudCommandRow = Omit<CloudCommandRow, "envelope" | "acknowledgement"> & {
  readonly envelope: CloudCommandEnvelopeV1;
  readonly acknowledgement?: CloudCommandAcknowledgementV1 | null;
};

export function commandBodyMaxBytes(kind: CommandBodyKind) {
  // ciphertext expands in base64; reserve the bounded authenticated header too.
  return Math.ceil((((kind === "command" ? 4 * 1024 * 1024 : 262_144) + 16) * 4) / 3) + 4096;
}

export function commandBodyDigest(bytes: Uint8Array) {
  return bytesToHex(sha256(bytes));
}

export function commandBodyReference(envelope: CloudCommandEnvelopeV1): CloudCommandReferenceV1;
export function commandBodyReference(envelope: CloudCommandResultEnvelopeV1): CloudCommandResultReferenceV1;
export function commandBodyReference(envelope: CloudCommandEnvelopeV1 | CloudCommandResultEnvelopeV1): CloudCommandReferenceV1 | CloudCommandResultReferenceV1;
export function commandBodyReference(envelope: CloudCommandEnvelopeV1 | CloudCommandResultEnvelopeV1) {
  const canonical = "requesting_device_id" in envelope
    ? parseCloudCommandEnvelope(envelope)
    : parseCloudCommandResultEnvelope(envelope);
  const { ciphertext: _, ...header } = canonical;
  return { ...header, body: commandBodyDigest(new TextEncoder().encode(JSON.stringify(canonical))) };
}

export async function readCommandBody(body: ReadableStream<Uint8Array> | null, maximum: number) {
  if (!body) throw new CommandBodyRejectedError("encrypted command body is missing");
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    for (;;) {
      const next = await reader.read();
      if (next.done) break;
      length += next.value.byteLength;
      if (length > maximum) throw new CommandBodyRejectedError("encrypted command body exceeds its size limit");
      chunks.push(next.value);
    }
  } catch (error) {
    await reader.cancel().catch(() => {});
    throw error;
  } finally {
    reader.releaseLock();
  }
  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  return bytes;
}

export function createCloudCommandBodies(options: {
  readonly origin: string;
  readonly authorization: () => {
    readonly auth?: string;
    readonly credentials?: RequestCredentials;
  };
  readonly fetch?: (input: string, init?: RequestInit) => Promise<Response>;
}) {
  const request = (kind: CommandBodyKind, digest: string, init?: RequestInit) => {
    const auth = options.authorization();
    return (options.fetch ?? fetch)(`${options.origin}/command-bodies/${kind}/${digest}`, {
      ...init,
      ...(auth.credentials ? { credentials: auth.credentials } : {}),
      headers: {
        ...(auth.auth ? { authorization: `Bearer ${auth.auth}` } : {}),
        ...(init?.headers ?? {}),
      },
    });
  };
  const upload = async <T extends CloudCommandEnvelopeV1 | CloudCommandResultEnvelopeV1>(
    kind: CommandBodyKind,
    envelope: T,
  ) => {
    const reference = commandBodyReference(envelope);
    const response = await request(kind, reference.body, {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(envelope),
    });
    await response.body?.cancel();
    if (!response.ok) {
      const message = `encrypted ${kind} body upload failed (${response.status})`;
      throw [400, 413, 422].includes(response.status)
        ? new CommandBodyRejectedError(message)
        : new Error(message);
    }
    return reference;
  };
  const load = async (
    kind: CommandBodyKind,
    reference: CloudCommandReferenceV1 | CloudCommandResultReferenceV1,
    deadlineAtMs?: number,
  ) => {
    const response = await request(
      kind,
      reference.body,
      deadlineAtMs === undefined
        ? undefined
        : {
            signal: AbortSignal.timeout(Math.max(0, deadlineAtMs - Date.now())),
          },
    );
    if (!response.ok) {
      await response.body?.cancel();
      throw new Error(`encrypted ${kind} body fetch failed (${response.status})`);
    }
    const bytes = await readCommandBody(response.body, commandBodyMaxBytes(kind));
    return decodeCommandBody(kind, reference, bytes);
  };
  const bodies = {
    async storeCommand(value: CloudCommandEnvelopeV1) {
      return parseCloudCommandReference(await upload("command", parseCloudCommandEnvelope(value)));
    },
    async storeAcknowledgement(
      value: CloudCommandAcknowledgementV1,
    ): Promise<CloudCommandAcknowledgementReferenceV1> {
      const ack = parseCloudCommandAcknowledgement(value);
      return parseCloudCommandAcknowledgementReference({
        ...ack,
        ...(ack.result ? { result: await upload("result", ack.result) } : {}),
      });
    },
    async loadCommand(
      value: unknown,
      deadlineAtMs?: number,
    ): Promise<CloudCommandEnvelopeV1> {
      const stored = parseCloudCommandStoredEnvelope(value);
      return "ciphertext" in stored ? stored : parseCloudCommandEnvelope(
        await load("command", stored, deadlineAtMs),
      );
    },
    async loadAcknowledgement(
      value: unknown,
      deadlineAtMs?: number,
    ): Promise<CloudCommandAcknowledgementV1> {
      const ack = parseCloudCommandStoredAcknowledgement(value);
      return parseCloudCommandAcknowledgement({
        ...ack,
        ...(ack.result
          ? {
              result: "ciphertext" in ack.result ? ack.result : await load(
                "result",
                ack.result,
                deadlineAtMs,
              ),
            }
          : {}),
      });
    },
    async hydrateRow(
      row: CloudCommandRow,
      deadlineAtMs?: number,
    ): Promise<HydratedCloudCommandRow> {
      return {
        ...row,
        envelope: await bodies.loadCommand(row.envelope, deadlineAtMs),
        acknowledgement: row.acknowledgement
          ? await bodies.loadAcknowledgement(row.acknowledgement, deadlineAtMs)
          : null,
      };
    },
  };
  return bodies;
}

export function decodeCommandBody(
  kind: CommandBodyKind,
  reference: CloudCommandReferenceV1 | CloudCommandResultReferenceV1,
  bytes: Uint8Array,
) {
  if (commandBodyDigest(bytes) !== reference.body)
    throw new Error("encrypted command body digest mismatch");
  const value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  const envelope = kind === "command" ? parseCloudCommandEnvelope(value) : parseCloudCommandResultEnvelope(value);
  // the reference authenticates the original stored bytes, which may predate
  // canonical writes. compare every routing field separately from that digest.
  const { body: _, ...expectedHeader } = reference;
  const { ciphertext: __, ...actualHeader } = envelope;
  if (!sameCommandReference(expectedHeader, actualHeader))
    throw new Error("encrypted command body context mismatch");
  return envelope;
}

export function sameCommandReference(a: object, b: object) {
  const entries = (v: object) => Object.entries(v).sort(([a], [b]) => a.localeCompare(b));
  return JSON.stringify(entries(a)) === JSON.stringify(entries(b));
}

export function withCloudCommandBodies(
  codec: EncryptedColumnCodec,
  bodies: ReturnType<typeof createCloudCommandBodies>,
  sealTask?: (mutation: PushMutation) => Promise<CloudCommandEnvelopeV1>,
): EncryptedColumnCodec {
  return {
    ...codec,
    id: `${codec.id}:r2-command-bodies-v1`,
    async encodePush(body) {
      const mutations = [];
      for (const mutation of body.mutations) {
        if (isTaskWriteMutation(mutation.name?.replace('.', '|'))) {
          try {
            if (!sealTask) throw new TaskDeliveryError('identity');
            const reference = await bodies.storeCommand(await sealTask(mutation));
            mutations.push({ ...mutation, name: 'cloud_command|enqueue', args: [reference] });
          } catch (error) {
            if (!(error instanceof TaskDeliveryError || error instanceof CommandBodyRejectedError)) throw error;
            const reason = error instanceof TaskDeliveryError ? error.reason : 'invalid';
            mutations.push({ ...mutation, name: 'cloud_command.reject', args: [{ task: reason }] });
          }
          continue;
        }
        const name = mutation.name?.replace("|", ".");
        let args = mutation.args;
        if (name === "cloud_command.enqueue") {
          if (args?.length !== 1) throw new Error("invalid cloud command arguments");
          const value = args[0] as Record<string, unknown>;
          // normalization also delivers sealed arguments already durable before activation.
          args = [
            "ciphertext" in value
              ? await bodies.storeCommand(parseCloudCommandEnvelope(value))
              : parseCloudCommandReference(value),
          ];
        } else if (name === "cloud_command.acknowledge") {
          if (args?.length !== 1) throw new Error("invalid cloud acknowledgement arguments");
          const value = args[0] as Record<string, unknown>;
          const result = value.result as Record<string, unknown> | undefined;
          args = [
            result && "ciphertext" in result
              ? await bodies.storeAcknowledgement(parseCloudCommandAcknowledgement(value))
              : parseCloudCommandAcknowledgementReference(value),
          ];
        }
        mutations.push({ ...mutation, ...(args ? { args } : {}) });
      }
      return codec.encodePush({ ...body, mutations });
    },
  };
}

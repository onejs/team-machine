import {
  commandBodyDigest,
  decodeCommandBody,
  commandBodyMaxBytes,
  commandBodyReference,
  CommandBodyRejectedError,
  readCommandBody,
  sameCommandReference,
  type CommandBodyKind,
} from "../../../features/tm/cloud/commandBodies";
import {
  parseCloudCommandEnvelope,
  parseCloudCommandStoredEnvelope,
  parseCloudCommandStoredResult,
  parseCloudCommandStoredAcknowledgement,
  parseCloudCommandAcknowledgement,
  parseCloudCommandAcknowledgementReference,
  parseCloudCommandResultEnvelope,
  type CloudCommandReferenceV1,
  type CloudCommandResultReferenceV1,
} from "../../../features/tm/cloud/controlProtocol";

export type BodyClaims = {
  readonly networkID: string;
  readonly deviceID: string;
  readonly sourceID?: string;
  readonly role: string;
};

export class CommandBodyStorageError extends Error {}

async function storageIO<T>(operation: () => Promise<T>): Promise<T> {
  try {
    return await operation();
  } catch (error) {
    if (error instanceof CommandBodyRejectedError) throw error;
    throw new CommandBodyStorageError("command body storage temporarily unavailable");
  }
}

function ownsMachine(claims: BodyClaims, machineID: string) {
  return claims.role === "machine-writer" && claims.sourceID === machineID;
}

function canRead(
  claims: BodyClaims,
  reference: CloudCommandReferenceV1 | CloudCommandResultReferenceV1,
) {
  const deviceID =
    "requesting_device_id" in reference
      ? reference.requesting_device_id
      : reference.recipient_device_id;
  return (
    claims.networkID === reference.network_id &&
    (ownsMachine(claims, reference.machine_id) ||
      ((claims.role === "device" ||
        claims.role === "approver" ||
        ownsMachine(claims, claims.deviceID)) &&
        claims.deviceID === deviceID))
  );
}

export async function serveCommandBody(
  request: Request,
  bucket: R2Bucket | undefined,
  claims: BodyClaims,
  networkID: string,
): Promise<Response> {
  const match = new URL(request.url).pathname.match(
    /^\/[^/]+\/command-bodies\/(command|result)\/([a-f0-9]{64})$/,
  );
  if (!match) return Response.json({ error: "invalid command body route" }, { status: 404 });
  if (claims.networkID !== networkID)
    return Response.json({ error: "credential network mismatch" }, { status: 403 });
  if (!bucket) return Response.json({ error: "command body storage unavailable" }, { status: 503 });
  const kind = match[1] as CommandBodyKind;
  const digest = match[2]!;
  const key = `${networkID}/${kind}/${digest}`;
  if (request.method === "PUT") {
    try {
      const bytes = await readCommandBody(request.body, commandBodyMaxBytes(kind));
      if (commandBodyDigest(bytes) !== digest) throw new Error("command body digest mismatch");
      const value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
      const envelope =
        kind === "command"
          ? parseCloudCommandEnvelope(value)
          : parseCloudCommandResultEnvelope(value);
      if (envelope.network_id !== networkID)
        return Response.json({ error: "body network mismatch" }, { status: 403 });
      const permitted = canWrite(claims, envelope);
      if (!permitted)
        return Response.json(
          { error: "command body is outside credential scope" },
          { status: 403 },
        );
      const reference = commandBodyReference(envelope);
      if (reference.body !== digest)
        throw new Error("command body must use canonical envelope JSON");
      await storeCommandBody(bucket, kind, envelope);
      return new Response(null, { status: 204 });
    } catch (error) {
      return Response.json(
        { error: error instanceof Error ? error.message : "invalid command body" },
        { status: error instanceof CommandBodyStorageError ? 503 : 400 },
      );
    }
  }
  if (request.method !== "GET")
    return Response.json({ error: "method not allowed" }, { status: 405 });
  const object = await bucket.get(key);
  if (!object) return Response.json({ error: "command body not found" }, { status: 404 });
  const reference = JSON.parse(object.customMetadata?.reference ?? "null");
  if (!reference || !canRead(claims, reference)) {
    await object.body.cancel();
    return Response.json({ error: "command body is outside credential scope" }, { status: 403 });
  }
  return new Response(object.body, {
    headers: { "content-type": "application/json", "cache-control": "no-store" },
  });
}

// admission verifies that a small reference names an uploaded, validated body.
export async function assertStoredCommandReference(
  bucket: R2Bucket | undefined,
  kind: CommandBodyKind,
  value: CloudCommandReferenceV1 | CloudCommandResultReferenceV1,
) {
  if (!bucket) throw new Error("command body storage unavailable");
  const object = await storageIO(() => bucket.head(`${value.network_id}/${kind}/${value.body}`));
  if (
    !object ||
    !sameCommandReference(value, JSON.parse(object.customMetadata?.reference ?? "{}"))
  ) {
    throw new Error("command reference has no matching encrypted body");
  }
}

export type CommandStorageFormat = "inline" | "reference";

export function commandStorageFormat(value: unknown): CommandStorageFormat {
  if (value !== "inline" && value !== "reference") throw new Error("command storage format is not configured");
  return value;
}

function canWrite(claims: BodyClaims, value: { network_id: string; machine_id: string; requesting_device_id?: string }) {
  return claims.networkID === value.network_id && (value.requesting_device_id !== undefined
    ? value.requesting_device_id === claims.deviceID && (claims.role === "device" || claims.role === "approver" || ownsMachine(claims, claims.deviceID))
    : ownsMachine(claims, value.machine_id));
}

// create immutable objects before admitting a reference or replacing a row.
export function storeCommandBody(bucket: R2Bucket, kind: "command", value: unknown): Promise<CloudCommandReferenceV1>;
export function storeCommandBody(bucket: R2Bucket, kind: "result", value: unknown): Promise<CloudCommandResultReferenceV1>;
export function storeCommandBody(bucket: R2Bucket, kind: CommandBodyKind, value: unknown): Promise<CloudCommandReferenceV1 | CloudCommandResultReferenceV1>;
export async function storeCommandBody(bucket: R2Bucket, kind: CommandBodyKind, value: unknown) {
  const envelope = kind === "command" ? parseCloudCommandEnvelope(value) : parseCloudCommandResultEnvelope(value);
  const reference = commandBodyReference(envelope);
  const key = `${envelope.network_id}/${kind}/${reference.body}`;
  const existing = await storageIO(() => bucket.head(key));
  if (!existing) {
    await storageIO(() => bucket.put(key, JSON.stringify(envelope), {
      onlyIf: { etagDoesNotMatch: "*" },
      httpMetadata: { contentType: "application/json", cacheControl: "no-store" },
      customMetadata: { reference: JSON.stringify(reference) },
    }));
  }
  await assertStoredCommandReference(bucket, kind, reference);
  return reference;
}

export async function loadStoredCommandBody(bucket: R2Bucket, kind: CommandBodyKind, value: unknown) {
  const stored = kind === "command" ? parseCloudCommandStoredEnvelope(value) : parseCloudCommandStoredResult(value);
  if ("ciphertext" in stored) return stored;
  const object = await storageIO(() => bucket.get(`${stored.network_id}/${kind}/${stored.body}`));
  if (!object) throw new Error("command body not found");
  const bytes = await storageIO(() => readCommandBody(object.body, commandBodyMaxBytes(kind)));
  return decodeCommandBody(kind, stored, bytes);
}

// one boundary normalizes old wire messages and new references to the configured
// storage phase. mutation ids and encrypted payloads are never regenerated.
export async function normalizeCommandMutation(
  name: string,
  value: unknown,
  claims: BodyClaims,
  bucket: R2Bucket | undefined,
  format: CommandStorageFormat,
): Promise<unknown> {
  const normalize = async (kind: CommandBodyKind, body: unknown) => {
    const stored = kind === "command" ? parseCloudCommandStoredEnvelope(body) : parseCloudCommandStoredResult(body);
    if (!canWrite(claims, stored)) throw new Error("command body is outside credential scope");
    if (format === "inline" && "ciphertext" in stored) return stored;
    if (!bucket) throw new CommandBodyStorageError("command body storage unavailable");
    if (format === "reference" && "body" in stored) {
      await assertStoredCommandReference(bucket, kind, stored);
      return stored;
    }
    const envelope = await loadStoredCommandBody(bucket, kind, stored);
    return format === "inline" ? envelope : storeCommandBody(bucket, kind, envelope);
  };
  if (name === "cloud_command.enqueue") return normalize("command", value);
  const ack = parseCloudCommandStoredAcknowledgement(value);
  if (claims.role !== "machine-writer") throw new Error("command acknowledgement requires a machine writer");
  if (!ack.result) return parseCloudCommandAcknowledgement(ack);
  const result = await normalize("result", ack.result);
  const normalized = { ...ack, result };
  return format === "inline" ? parseCloudCommandAcknowledgement(normalized) : parseCloudCommandAcknowledgementReference(normalized);
}

// rejected commands still pass through the executor so their mutation ids are
// consumed and a malformed or oversized command cannot hold later heartbeats.
export async function normalizeCommandPush(push: any, claims: BodyClaims, bucket: R2Bucket | undefined, format: CommandStorageFormat, maximumBytes = 1_048_576) {
  if (!push || !Array.isArray(push.mutations)) throw new Error("invalid push mutations");
  const size = (value: unknown) => new TextEncoder().encode(JSON.stringify(value)).byteLength;
  let bytes = size(push);
  for (const mutation of push.mutations) {
    const name = mutation.name?.replace("|", ".");
    if (name !== "cloud_command.enqueue" && name !== "cloud_command.acknowledge") continue;
    const previous = size(mutation);
    try {
      if (!Array.isArray(mutation.args) || mutation.args.length !== 1) throw new Error("invalid command arguments");
      const normalized = await normalizeCommandMutation(name, mutation.args[0], claims, bucket, format);
      const next = { ...mutation, args: [normalized] };
      if (bytes - previous + size(next) > maximumBytes) throw new Error("command exceeds preparation format size limit");
      mutation.args = next.args;
    } catch (error) {
      if (error instanceof CommandBodyStorageError) throw error;
      mutation.name = "cloud_command.reject";
      if (Object.hasOwn(mutation, "args")) mutation.args = [];
    }
    bytes += size(mutation) - previous;
  }
  return push;
}

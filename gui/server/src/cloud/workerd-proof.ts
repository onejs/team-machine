import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { Zero } from "limesync/zero";
import { installHttpPullTransport } from "limesync/client";
import { createEncryptedColumnCodec } from "limesync/encryption";

import { queries } from "limesync:app/server";
import {
  MACHINE_WRITER_FLEET_POINT_QUERIES,
  MACHINE_WRITER_FLEET_STANDING_QUERIES,
} from "../../../features/tm/data/machineWriterFleetQueries";
import {
  teamMachineZeroSchema,
  type MessageRow,
  type ProjectRow,
  type SessionRow,
  type TaskRow,
} from "../../../features/tm/zeroSchema";
import type {
  DeviceKeyMaterialV1,
  DeviceKeyStore,
  StoredContentKeyV1,
} from "../../../features/tm/encryption/deviceKeyStoreContract";
import { createEdgeEncryptionEnrollmentTransport } from "../../../features/tm/encryption/edgeTransport";
import { EncryptionEnrollmentController } from "../../../features/tm/encryption/enrollment";
import {
  generateDeviceKeyMaterial,
  publicRecipient,
  wrapEnrollmentContentKey,
} from "../../../features/tm/encryption/enrollmentCrypto";
import { encodeBase64URL } from "../../../features/tm/encryption/encoding";
import { createTeamMachineCloudManifest } from "./schema";
import { createTeamMachineCloudCodec, loadCloudWriterConfig } from "./codec";
import { reconcileTeamMachineEnrollmentApprovals } from "./enrollment-approver";
import { enrollTeamMachineCloudMachine } from "./enroll-machine";
import { createSQLiteKVStoreProvider } from "./sqlite-kv";
import { wranglerEnvFile } from "./isolated-edge";
import { CLOUD_WRITER_ROLE, createCloudMutators, type CloudWriterContext } from "./mutators";
import type { CloudRowBatch } from "./batch";

const networkID = `proof-${crypto.randomUUID()}`;
const machineID = "machine-proof";
const phoneID = "phone-proof";
const intruderPhoneID = "phone-intruder";
const deviceToken = `device-${crypto.randomUUID()}-${crypto.randomUUID()}`;
const phoneToken = `phone-${crypto.randomUUID()}-${crypto.randomUUID()}`;
const intruderPhoneToken = `phone-${crypto.randomUUID()}-${crypto.randomUUID()}`;
const bootstrapAttackNetworkID = `bootstrap-attack-${crypto.randomUUID()}`;
const bootstrapAttackToken = `bootstrap-${crypto.randomUUID()}-${crypto.randomUUID()}`;
const writerToken = `writer-${crypto.randomUUID()}-${crypto.randomUUID()}`;
const adminKey = `admin-${crypto.randomUUID()}-${crypto.randomUUID()}`;
const capacityDevices = Array.from({ length: 15 }, (_, index) => ({
  token: `capacity-${index}-${crypto.randomUUID()}-${crypto.randomUUID()}`,
  networkID,
  deviceID: `capacity-${index}`,
  role: "device" as const,
}));
const codecIdentityKey = crypto.getRandomValues(new Uint8Array(32));
const codec = createEncryptedColumnCodec({
  manifest: createTeamMachineCloudManifest(networkID),
  keyring: {
    current: async () => ({ epoch: 1, key: codecIdentityKey }),
    get: async (epoch) => (epoch === 1 ? codecIdentityKey : undefined),
  },
});
const tokenRecords = JSON.stringify([
  {
    token: phoneToken,
    networkID,
    deviceID: phoneID,
    role: "device",
  },
  {
    token: intruderPhoneToken,
    networkID,
    deviceID: intruderPhoneID,
    role: "device",
  },
  {
    token: bootstrapAttackToken,
    networkID: bootstrapAttackNetworkID,
    deviceID: "bootstrap-attacker",
    role: "device",
  },
  {
    token: deviceToken,
    networkID,
    deviceID: machineID,
    role: "approver",
  },
  {
    token: writerToken,
    networkID,
    deviceID: machineID,
    sourceID: machineID,
    codecID: codec.compatibilityID,
    role: "machine-writer",
  },
  ...capacityDevices,
]);
const port = 9_500 + Math.floor(Math.random() * 300);
const stateRoot = await mkdtemp(join(tmpdir(), "team-machine-cloud-workerd-state-"));
const zeroStoreRoot = await mkdtemp(join(tmpdir(), "team-machine-cloud-workerd-zero-"));
const provisionRoot = await mkdtemp(join(tmpdir(), "team-machine-cloud-workerd-provision-"));
// credentials go in an owner-only file, never in argv: `--var` puts every
// token and the admin key in the process listing for any local user to read.
const envFile = join(stateRoot, "edge.env");
await writeFile(
  envFile,
  wranglerEnvFile({ TM_BETA_TOKENS: tokenRecords, ADMIN_KEY: adminKey }),
  { mode: 0o600 },
);
const server = Bun.spawn(
  [
    "node",
    "tools/node_modules/wrangler/wrangler-dist/cli.js",
    "dev",
    "--config",
    "server/wrangler.cloud.toml",
    "--local",
    "--persist-to",
    stateRoot,
    "--env-file",
    envFile,
    "--port",
    String(port),
  ],
  { cwd: join(import.meta.dir, "../../.."), stdout: "pipe", stderr: "pipe" },
);
const stdout = collect(server.stdout);
const stderr = collect(server.stderr);
const baseURL = `http://127.0.0.1:${port}`;
const origin = `${baseURL}/${networkID}`;
let transport: ReturnType<typeof installHttpPullTransport> | undefined;
let closeZeros: (() => Promise<void>) | undefined;
let proofComplete = false;

try {
  await waitForServer(`${baseURL}/health`);

  const unauthenticated = await fetch(`${origin}/encryption/enrollments`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: "{}",
  });
  assert.equal(unauthenticated.status, 401);
  const wrongNetwork = await fetch(`${baseURL}/wrong-network/encryption/enrollments/pending`, {
    headers: { authorization: `Bearer ${deviceToken}` },
  });
  assert.equal(wrongNetwork.status, 403);
  const oversizedEnrollment = await fetch(`${origin}/encryption/enrollments`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${deviceToken}`,
      "content-type": "application/json",
    },
    body: JSON.stringify({ padding: "x".repeat(17 * 1024) }),
  });
  assert.equal(oversizedEnrollment.status, 413);

  const bootstrapAttacker = generateDeviceKeyMaterial({
    deviceID: "bootstrap-attacker",
    randomBytes: secureRandom,
    createdAtMs: Date.now(),
  });
  const bootstrapAttackTransport = createEdgeEncryptionEnrollmentTransport({
    networkOrigin: `${baseURL}/${bootstrapAttackNetworkID}`,
    authToken: bootstrapAttackToken,
  });
  const bootstrapCreate = {
    version: 1,
    device_id: bootstrapAttacker.deviceID,
    recipient: publicRecipient(bootstrapAttacker),
  } as const;
  const bootstrapCreatedResponse = await fetch(
    `${baseURL}/${bootstrapAttackNetworkID}/encryption/enrollments`,
    {
      method: "POST",
      headers: {
        authorization: `Bearer ${bootstrapAttackToken}`,
        "content-type": "application/json",
      },
      body: JSON.stringify(bootstrapCreate),
    },
  );
  assert.equal(bootstrapCreatedResponse.status, 201);
  const bootstrapPending = (await bootstrapCreatedResponse.json()) as { enrollment_request_id: string };
  const bootstrapRetryResponse = await fetch(
    `${baseURL}/${bootstrapAttackNetworkID}/encryption/enrollments`,
    {
      method: "POST",
      headers: {
        authorization: `Bearer ${bootstrapAttackToken}`,
        "content-type": "application/json",
      },
      body: JSON.stringify(bootstrapCreate),
    },
  );
  assert.equal(bootstrapRetryResponse.status, 200);
  assert.equal(
    ((await bootstrapRetryResponse.json()) as { enrollment_request_id: string }).enrollment_request_id,
    bootstrapPending.enrollment_request_id,
  );
  const bootstrapSeal = wrapEnrollmentContentKey({
    networkID: bootstrapAttackNetworkID,
    epoch: 1,
    enrollmentRequestID: bootstrapPending.enrollment_request_id,
    recipientDeviceID: bootstrapAttacker.deviceID,
    recipient: publicRecipient(bootstrapAttacker),
    contentKey: secureRandom(32),
    randomBytes: secureRandom,
  });
  await assert.rejects(
    bootstrapAttackTransport.storeWrappedContentKey({
      version: 1,
      wrap: bootstrapSeal.wrap,
      possession_proof: bootstrapSeal.possessionProof,
    }),
    /cloud enrollment failed \(403\): only the machine approver can bootstrap epoch 1/,
  );

  const enrollmentTransport = createEdgeEncryptionEnrollmentTransport({
    networkOrigin: origin,
    authToken: deviceToken,
  });
  const machineKey = generateDeviceKeyMaterial({
    deviceID: machineID,
    randomBytes: secureRandom,
    createdAtMs: Date.now(),
  });
  const machinePath = join(provisionRoot, "machine.json");
  const configPath = join(provisionRoot, "cloud-writer.json");
  const keyringPath = join(provisionRoot, "cloud-keyring.json");
  const connectPath = join(provisionRoot, "cloud-connect.json");
  const expectedPhonePath = join(provisionRoot, "cloud-control", "expected-phone.json");
  await writeFile(
    machinePath,
    JSON.stringify({
      id: machineID,
      encryption_keypair: {
        version: 1,
        algorithm: "X25519",
        public_key: encodeBase64URL(machineKey.publicKey),
        private_key: encodeBase64URL(machineKey.privateKey),
      },
    }),
    { mode: 0o600 },
  );
  const provisioned = await enrollTeamMachineCloudMachine({
    networkOrigin: origin,
    deviceToken,
    writerToken,
    phoneDeviceID: phoneID,
    phoneToken,
    tunnelOrigin: "https://machine-proof.example.com",
    machinePath,
    configPath,
    keyringPath,
    connectPath,
    expectedPhonePath,
  });
  const active = provisioned.status;
  const contentKey = provisioned.contentKey;
  assert.equal(active.state, "active");
  assert.deepEqual(active.acknowledged_epochs, [1]);
  assert.deepEqual(JSON.parse(await readFile(expectedPhonePath, "utf8")), {
    version: 1,
    network_id: networkID,
    device_id: phoneID,
  });
  const connect = JSON.parse(await readFile(connectPath, "utf8"));
  assert.deepEqual(Object.keys(connect).sort(), [
    "cloud_device_id",
    "cloud_device_token",
    "cloud_origin",
    "version",
  ]);
  assert.equal(connect.cloud_origin, origin);
  assert.equal(connect.cloud_device_id, phoneID);
  assert.equal(connect.cloud_device_token, phoneToken);
  const coordinatorConfig = JSON.parse(await readFile(configPath, "utf8"));
  assert.equal(coordinatorConfig.approvesDeviceEnrollments, true);
  assert.equal(coordinatorConfig.enrollmentAuthToken, deviceToken);

  const retried = await enrollTeamMachineCloudMachine({
    networkOrigin: origin,
    deviceToken,
    writerToken,
    phoneDeviceID: phoneID,
    phoneToken,
    tunnelOrigin: "https://machine-proof.example.com",
    machinePath,
    configPath,
    keyringPath,
    connectPath,
    expectedPhonePath,
  });
  assert.equal(retried.status.enrollment_request_id, active.enrollment_request_id);
  assert.deepEqual(retried.contentKey, contentKey);

  // the machine's writer and approver tokens share a deviceID, so the wrap
  // fetch must gate on role. A writer holds no recipient key and must never be
  // able to pull the HPKE-wrapped content key for the machine it writes for.
  const writerWrapURL = `${origin}/encryption/enrollments/${encodeURIComponent(
    active.enrollment_request_id,
  )}/wraps/1`;
  const writerWrapFetch = await fetch(writerWrapURL, {
    headers: { authorization: `Bearer ${writerToken}` },
  });
  assert.equal(writerWrapFetch.status, 403);
  assert.equal(((await writerWrapFetch.json()) as { error: string }).error, "enrollment role is not allowed");
  const approverWrapFetch = await fetch(writerWrapURL, {
    headers: { authorization: `Bearer ${deviceToken}` },
  });
  assert.equal(approverWrapFetch.status, 200);
  assert.ok(((await approverWrapFetch.json()) as { ciphertext: string }).ciphertext);

  const writerAck = await fetch(
    `${origin}/encryption/enrollments/${encodeURIComponent(
      active.enrollment_request_id,
    )}/ack`,
    {
      method: "POST",
      headers: {
        authorization: `Bearer ${writerToken}`,
        "content-type": "application/json",
      },
      body: JSON.stringify({ version: 1, epoch: 1 }),
    },
  );
  assert.equal(writerAck.status, 403);
  assert.equal(((await writerAck.json()) as { error: string }).error, "enrollment role is not allowed");

  const participantNetworkPath = join(provisionRoot, "network.json");
  const participantConnectPath = join(provisionRoot, "participant-cloud-connect.json");
  await writeFile(participantNetworkPath, "{}", { mode: 0o600 });
  await writeFile(participantConnectPath, JSON.stringify(connect), { mode: 0o600 });
  await enrollTeamMachineCloudMachine({
    networkOrigin: origin,
    deviceToken,
    writerToken,
    phoneDeviceID: phoneID,
    phoneToken,
    tunnelOrigin: "https://machine-proof.example.com",
    machinePath,
    configPath,
    keyringPath,
    connectPath: participantConnectPath,
    networkPath: participantNetworkPath,
    expectedPhonePath,
  });
  await assert.rejects(readFile(participantConnectPath), { code: "ENOENT" });
  const participantConfig = JSON.parse(await readFile(configPath, "utf8"));
  assert.equal(participantConfig.approvesDeviceEnrollments, false);
  assert.equal("enrollmentAuthToken" in participantConfig, false);

  const intruderTransport = createEdgeEncryptionEnrollmentTransport({
    networkOrigin: origin,
    authToken: intruderPhoneToken,
  });
  const intruderKey = generateDeviceKeyMaterial({
    deviceID: intruderPhoneID,
    randomBytes: secureRandom,
    createdAtMs: Date.now(),
  });
  const intruderPending = await intruderTransport.createEnrollment({
    version: 1,
    device_id: intruderPhoneID,
    recipient: publicRecipient(intruderKey),
  });
  await assert.rejects(
    intruderTransport.cancelEnrollment(intruderPending.enrollment_request_id),
    /cloud enrollment failed \(403\)/,
  );
  await enrollmentTransport.cancelEnrollment(intruderPending.enrollment_request_id);
  await assert.rejects(
    intruderTransport.getEnrollment(intruderPending.enrollment_request_id),
    /cloud enrollment failed \(404\): enrollment_not_found/,
  );
  const persistedConfig = await loadCloudWriterConfig(configPath);
  const enrolledCodec = await createTeamMachineCloudCodec(persistedConfig);
  assert.equal(enrolledCodec.compatibilityID, codec.compatibilityID);
  const canary = `CF_BLIND_${crypto.randomUUID()}`;
  const sessionID = `session-${crypto.randomUUID()}`;
  const messageID = `message-${crypto.randomUUID()}`;
  const projectID = `project-${crypto.randomUUID()}`;
  const taskID = `task-${crypto.randomUUID()}`;

  const phoneStore = createMemoryDeviceKeyStore();
  const phoneEdgeTransport = createEdgeEncryptionEnrollmentTransport({
    networkOrigin: origin,
    authToken: phoneToken,
  });
  const phoneEnrollment = new EncryptionEnrollmentController({
    store: phoneStore,
    expectedNetworkID: networkID,
    transport: phoneEdgeTransport,
    randomBytes: secureRandom,
  });
  const phonePrepared = await phoneEnrollment.preparePostQREnrollment(phoneID);
  const phonePending = await phoneEnrollment.submitPreparedEnrollment(phonePrepared);
  assert.equal(phonePending.current_epoch, 1);
  const edgeOnlyPending = await intruderTransport.createEnrollment({
    version: 1,
    device_id: intruderPhoneID,
    recipient: publicRecipient(intruderKey),
  });
  const approval = await reconcileTeamMachineEnrollmentApprovals({
    networkID,
    epoch: 1,
    contentKey,
    machineKey,
    transport: enrollmentTransport,
    local: { origin: "http://127.0.0.1:7777", headers: { "x-team-machine-cloud-writer": "proof" } },
    randomBytes: secureRandom,
    fetch: (async () =>
      Response.json({
        version: 1,
        recipients: [
          {
            version: 1,
            device_id: phoneID,
            public_key: phonePrepared.request.recipient.public_key,
            key_fingerprint: phonePrepared.request.recipient.key_fingerprint,
            paired_at_ms: Date.now(),
          },
        ],
      })) as unknown as typeof fetch,
  });
  assert.deepEqual(approval, { approved: 1, cancelled: 1 });
  await assert.rejects(
    intruderTransport.getEnrollment(edgeOnlyPending.enrollment_request_id),
    /cloud enrollment failed \(404\): enrollment_not_found/,
  );
  const phoneWrapped = await phoneEdgeTransport.getEnrollment(
    phonePending.enrollment_request_id,
  );
  const divergent = wrapEnrollmentContentKey({
    networkID,
    epoch: 1,
    enrollmentRequestID: phonePending.enrollment_request_id,
    recipientDeviceID: phoneID,
    recipient: phonePending.recipient,
    contentKey,
    randomBytes: secureRandom,
  });
  await assert.rejects(
    enrollmentTransport.storeWrappedContentKey({
      version: 1,
      wrap: divergent.wrap,
      possession_proof: divergent.possessionProof,
    }),
    /cloud enrollment failed \(409\): wrapped-key slot is immutable/,
  );
  const phoneActive = await phoneEnrollment.activatePendingEnrollment(phoneWrapped);
  await phoneEnrollment.hydrateKeyring(phoneActive);
  assert.deepEqual(await phoneEnrollment.keyring.get(1), contentKey);

  let encodedPush = "";
  let encodedPull = "";
  let markMachineWriterRefused: (() => void) | undefined;
  const machineWriterRefused = new Promise<void>((resolve) => {
    markMachineWriterRefused = resolve;
  });
  const captureFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(
      typeof input === "string" ? input : input instanceof URL ? input : input.url,
    );
    if (url.pathname.endsWith("/push")) encodedPush = String(init?.body ?? "");
    const response = await fetch(input, init);
    if (url.pathname.endsWith("/pull")) {
      const body = await response.clone().text();
      encodedPull += body;
      if (
        response.status === 400 &&
        body.includes("machine writer query is outside its machine scope")
      ) {
        markMachineWriterRefused?.();
      }
    }
    return response;
  }) as typeof fetch;
  transport = installHttpPullTransport({
    origin,
    payloadCodec: enrolledCodec,
    fetch: captureFetch,
  });
  const mutators = createCloudMutators({
    networkID,
    codecID: enrolledCodec.compatibilityID,
  });
  const writerContext: CloudWriterContext = {
    role: CLOUD_WRITER_ROLE,
    sourceID: machineID,
    networkID,
  };
  const writerZero = new Zero({
    server: origin,
    userID: machineID,
    auth: writerToken,
    schema: teamMachineZeroSchema,
    mutators,
    context: writerContext,
    kvStore: createSQLiteKVStoreProvider(zeroStoreRoot),
    storageKey: `team-machine-cloud-workerd-proof-${networkID}`,
  });
  const readerZero = new Zero({
    server: origin,
    userID: phoneID,
    auth: phoneToken,
    schema: teamMachineZeroSchema,
    mutators,
    context: writerContext,
    kvStore: createSQLiteKVStoreProvider(zeroStoreRoot),
    storageKey: `team-machine-cloud-workerd-proof-reader-${networkID}`,
  });
  const blindWriterZero = new Zero({
    server: origin,
    userID: machineID,
    auth: writerToken,
    schema: teamMachineZeroSchema,
    mutators,
    context: writerContext,
    kvStore: createSQLiteKVStoreProvider(zeroStoreRoot),
    storageKey: `team-machine-cloud-workerd-proof-blind-writer-${networkID}`,
  });
  closeZeros = async () => {
    await Promise.all([writerZero.close(), readerZero.close(), blindWriterZero.close()]);
  };

  const batch: CloudRowBatch = {
    version: 1,
    networkID,
    schemaID: "agentbus-cloud-v1",
    codecID: enrolledCodec.compatibilityID,
    sourceID: machineID,
    ackedSeq: 0,
    fromSeq: 1,
    sequenceEpoch: 1,
    throughSeq: 4,
    rows: [
      {
        version: 1,
        seq: 1,
        op: "put",
        table: "session",
        key: { id: sessionID },
        value: {
          id: sessionID,
          machine_id: machineID,
          project_id: null,
          worktree_id: null,
          pid: 42,
          command: ["codex", canary],
          launch_account: null,
          cwd: `/private/${canary}`,
          scope: `scope-${canary}`,
          harness: "codex",
          kind: "worker",
          headless: true,
          runner_options: {},
          runner_schema: null,
          agent_commands: null,
          launch_receipt: null,
          workflow: null,
          lifecycle_cause: null,
          lifecycle_events: null,
          pending_question: null,
          execution_target: null,
          skills: null,
          parent_id: null,
          state: "running",
          awaiting_answer: false,
          awaiting_answer_has_options: false,
          summarize_available: true,
          summarizer_status: null,
          title: canary,
          slug: null,
          model: "proof-model",
          effort: "high",
          started_at_ms: 1,
          exited_at_ms: null,
          last_state_change_ms: 1,
          latest_summary_headline: canary,
          latest_summary_slug: null,
          latest_summary_body: canary,
          latest_summary_seq: 1,
          latest_summary_ts_ms: 1,
          latest_summary_delta_title: null,
          latest_summary_suggested_replies: [canary],
          latest_summary_status: "working",
          latest_summary_status_confidence: 1,
        },
      },
      {
        version: 1,
        seq: 2,
        op: "put",
        table: "message",
        key: { id: messageID },
        value: {
          id: messageID,
          session_id: sessionID,
          seq: 1,
          kind: "assistant",
          title: canary,
          body: canary,
          status: "complete",
          options: [canary],
          sender: null,
          ts_ms: 1,
        },
      },
      {
        version: 1,
        seq: 3,
        op: "put",
        table: "project",
        key: { project_id: projectID },
        value: {
          project_id: projectID,
          color_slot: 0,
          machine_id: machineID,
          name: canary,
          cwd: `/private/${canary}`,
          git_root: null,
          root_commit: null,
          branch: null,
          head: null,
          scope: `scope-${canary}`,
        },
      },
      {
        version: 1,
        seq: 4,
        op: "put",
        table: "task",
        key: { id: taskID },
        value: {
          id: taskID,
          machine_id: machineID,
          project: projectID,
          title: canary,
          status: "open",
          body: canary,
          active_form: null,
          assignees: [canary],
          labels: [canary],
          priority: 3,
          parent_id: null,
          blocked_by: [canary],
          placement: "fleet",
          backend: "git",
          claimed_by: null,
          claimed_at: null,
          sessions: [],
          commits: [],
          recovery_ref: null,
          evidence: { summary: canary },
          links: [],
          extra: {},
          created_at: 1,
          updated_at: 1,
        },
      },
    ],
  };

  const mutationResult = await withTimeout(
    writerZero.mutate(mutators.cloud.applyBatch(batch)).server,
    8_000,
    "cloud mutation",
  );
  assert.equal(mutationResult.type, "success");
  assert.ok(encodedPush.includes("orez-e1."));
  assert.ok(!encodedPush.includes(canary));

  // THE SHAPE THIS PROOF COULD NOT SEE, and the reason a green run let a fleet
  // outage ship. Everything above sends a session row and that session's
  // message rows in ONE batch, so `assertRowsOwned` resolves ownership from the
  // batch itself and the stored-session lookup is never reached.
  //
  // A machine that has been running through a silent window is in the opposite
  // state: its session rows were enqueued, acknowledged by an edge that stored
  // nothing, and compacted out of its outbox, while the message rows for those
  // sessions stayed queued. The edge must REFUSE those, and it must refuse them
  // loudly rather than accepting rows it cannot attribute.
  const orphanedSessionID = `${sessionID}-orphaned`;
  const orphanBatch = {
    ...batch,
    ackedSeq: batch.throughSeq,
    fromSeq: batch.throughSeq + 1,
    throughSeq: batch.throughSeq + 1,
    rows: [
      {
        version: 1 as const,
        seq: batch.throughSeq + 1,
        op: "put" as const,
        table: "message",
        key: { id: `${orphanedSessionID}:m1` },
        value: {
          id: `${orphanedSessionID}:m1`,
          session_id: orphanedSessionID,
          seq: 1,
          kind: "message",
          title: `${canary}-orphan`,
          body: `${canary}-orphan`,
          ts_ms: 2_000,
        },
      },
    ],
  };
  const orphanResult = await withTimeout(
    writerZero.mutate(mutators.cloud.applyBatch(orphanBatch as never)).server,
    8_000,
    "orphaned message batch",
  );
  assert.equal(
    orphanResult.type,
    "error",
    "the edge accepted a message row for a session it has never seen",
  );
  assert.match(
    orphanResult.error?.message ?? "",
    /not owned by source/,
    "the edge refused the orphaned batch for the wrong reason",
  );
  const orphanStored = await withTimeout(
    adminSQL(
      `${origin}/admin/sql`,
      adminKey,
      "SELECT count(*) AS n FROM message WHERE session_id = ?",
      [orphanedSessionID],
    ),
    8_000,
    "orphaned message at rest",
  );
  assert.equal(Number(orphanStored[0]?.n ?? -1), 0);

  const fleetRows = await withTimeout(
    Promise.all(
      Object.entries(MACHINE_WRITER_FLEET_STANDING_QUERIES).map(async ([name, fleetQuery]) => [
        name,
        await writerZero.run(fleetQuery.query() as never, { type: "complete" }),
      ] as const),
    ),
    8_000,
    "machine writer fleet queries",
  );
  const fleetRowsByName = Object.fromEntries(fleetRows);
  assert.ok(Object.values(fleetRowsByName).every(Array.isArray));
  assert.ok(
    (fleetRowsByName.sessions as readonly { id: string }[]).some(
      (session) => session.id === sessionID,
    ),
  );
  const phoneSessions = (await withTimeout(
    readerZero.run(queries.session.sessions() as never, { type: "complete" }),
    5_000,
    "phone session list",
  )) as readonly SessionRow[];
  const phoneSession = phoneSessions.find((session) => session.id === sessionID);
  assert.ok(phoneSession, "a newly connected phone receives the published session row");
  const [pointRoute, pointProject, pointSession, pointWorktree] = await withTimeout(
    Promise.all([
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.route.query({ machine_id: machineID }) as never,
        { type: "complete" },
      ),
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.project.query({ project_id: projectID }) as never,
        { type: "complete" },
      ),
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.session.query({ id: sessionID }) as never,
        { type: "complete" },
      ),
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.worktree.query({ worktree_id: "missing" }) as never,
        { type: "complete" },
      ),
    ]),
    8_000,
    "machine writer fleet point queries",
  );
  assert.equal(pointRoute, undefined);
  assert.equal((pointProject as { project_id?: string } | undefined)?.project_id, projectID);
  assert.equal((pointSession as { id?: string } | undefined)?.id, sessionID);
  assert.equal(pointWorktree, undefined);

  const pulled = (await withTimeout(
    readerZero.run(queries.message.messageById({ id: messageID }) as never, {
      type: "complete",
    }),
    5_000,
    "decrypted message row",
  )) as MessageRow | undefined;
  assert.equal(pulled?.title, canary);
  assert.equal(pulled?.body, canary);
  assert.deepEqual(pulled?.options, [canary]);
  const pulledProject = (await withTimeout(
    readerZero.run(queries.project.projectById({ project_id: projectID }) as never, {
      type: "complete",
    }),
    5_000,
    "decrypted project row",
  )) as ProjectRow | undefined;
  assert.equal(pulledProject?.name, canary);
  const pulledTask = (await withTimeout(
    readerZero.run(queries.task.taskById({ id: taskID }) as never, {
      type: "complete",
    }),
    5_000,
    "decrypted task row",
  )) as TaskRow | undefined;
  assert.equal(pulledTask?.title, canary);
  assert.equal(pulledTask?.body, canary);
  const forbiddenQuery = blindWriterZero.preload(
    queries.message.messageById({ id: messageID }) as never,
  );
  await withTimeout(machineWriterRefused, 5_000, "machine writer query refusal");
  forbiddenQuery.cleanup();
  assert.ok(encodedPull.includes("orez-e1."));
  assert.ok(!encodedPull.includes(canary));

  const raw = await adminSQL(
    `${origin}/admin/sql`,
    adminKey,
    "SELECT command, cwd, title, latest_summary_body FROM session WHERE id = ?",
    [sessionID],
  );
  assert.equal(raw.length, 1);
  for (const value of Object.values(raw[0])) {
    assert.equal(typeof value, "string");
    assert.ok((value as string).startsWith("orez-e1."));
    assert.ok(!(value as string).includes(canary));
  }
  const rawProject = await adminSQL(
    `${origin}/admin/sql`,
    adminKey,
    "SELECT name, cwd FROM project WHERE project_id = ?",
    [projectID],
  );
  const rawTask = await adminSQL(
    `${origin}/admin/sql`,
    adminKey,
    "SELECT title, body, assignees, evidence FROM task WHERE id = ?",
    [taskID],
  );
  for (const row of [rawProject[0], rawTask[0]]) {
    assert.ok(row);
    for (const value of Object.values(row)) {
      assert.equal(typeof value, "string");
      assert.ok((value as string).startsWith("orez-e1."));
      assert.ok(!(value as string).includes(canary));
    }
  }

  for (const [index, device] of capacityDevices.entries()) {
    const key = generateDeviceKeyMaterial({
      deviceID: device.deviceID,
      randomBytes: secureRandom,
      createdAtMs: Date.now(),
    });
    const capacityTransport = createEdgeEncryptionEnrollmentTransport({
      networkOrigin: origin,
      authToken: device.token,
    });
    const create = capacityTransport.createEnrollment({
      version: 1,
      device_id: device.deviceID,
      recipient: publicRecipient(key),
    });
    if (index < 14) await create;
    else await assert.rejects(create, /cloud enrollment failed \(409\): enrollment registry is at capacity/);
  }

  console.log(
    JSON.stringify({
      ok: true,
      networkID,
      enrollmentRequestID: active.enrollment_request_id,
      codecID: enrolledCodec.compatibilityID,
      phoneSessionID: phoneSession.id,
      rawStorage: raw[0],
      recovered: { title: pulled?.title, body: pulled?.body, options: pulled?.options },
      recoveredProject: pulledProject?.name,
      recoveredTask: { title: pulledTask?.title, body: pulledTask?.body },
      secondEnrollmentRequestID: phoneActive.enrollment_request_id,
    }),
  );
  proofComplete = true;
} finally {
  await closeZeros?.();
  transport?.uninstall();
  server.kill("SIGTERM");
  await server.exited;
  const logs = `${await stdout}${await stderr}`;
  if (!proofComplete) console.error(logs);
  // The canary is declared after startup, so any appearance here came from a
  // request/error log. Orez logs only routing and counters.
  assert.ok(!logs.includes("CF_BLIND_"));
  await rm(stateRoot, { recursive: true, force: true });
  await rm(zeroStoreRoot, { recursive: true, force: true });
  await rm(provisionRoot, { recursive: true, force: true });
}

async function waitForServer(url: string) {
  for (let attempt = 0; attempt < 150; attempt++) {
    try {
      if ((await fetch(url)).ok) return;
    } catch {}
    await Bun.sleep(100);
  }
  throw new Error("Team Machine cloud workerd did not become ready");
}

function withTimeout<Value>(promise: Promise<Value>, timeoutMs: number, label: string) {
  return Promise.race([
    promise,
    new Promise<never>((_, reject) =>
      setTimeout(() => reject(new Error(`${label} timed out after ${timeoutMs}ms`)), timeoutMs),
    ),
  ]);
}

async function adminSQL(url: string, adminKey: string, query: string, params: readonly unknown[]) {
  const response = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json", "x-admin-key": adminKey },
    body: JSON.stringify({
      query,
      params: params.map((value) => {
        if (typeof value === "string") return { kind: "text", value };
        if (typeof value === "number" && Number.isInteger(value)) {
          return { kind: "integer", value: String(value) };
        }
        if (typeof value === "number") return { kind: "real", value };
        if (value === null) return { kind: "null" };
        throw new Error("unsupported proof SQL parameter");
      }),
    }),
  });
  assert.equal(response.ok, true, await response.clone().text());
  return ((await response.json()) as { rows: Record<string, unknown>[] }).rows;
}

async function collect(stream: ReadableStream<Uint8Array> | null) {
  return stream ? new Response(stream).text() : "";
}

function secureRandom(length: number) {
  return crypto.getRandomValues(new Uint8Array(length));
}

function createMemoryDeviceKeyStore(): DeviceKeyStore {
  let deviceKeys: DeviceKeyMaterialV1[] = [];
  let contentKeys: StoredContentKeyV1[] = [];
  return {
    async availability() {
      return { available: true as const, provider: "one-secure-store" as const };
    },
    async listDeviceKeys(deviceID) {
      return deviceKeys.filter((key) => key.deviceID === deviceID);
    },
    async saveDeviceKey(key) {
      deviceKeys = deviceKeys.filter(
        (candidate) =>
          candidate.deviceID !== key.deviceID || candidate.keyFingerprint !== key.keyFingerprint,
      );
      deviceKeys.push({
        ...key,
        publicKey: key.publicKey.slice(),
        privateKey: key.privateKey.slice(),
      });
    },
    async removeDeviceKey(deviceID, keyFingerprint) {
      deviceKeys = deviceKeys.filter(
        (key) => key.deviceID !== deviceID || key.keyFingerprint !== keyFingerprint,
      );
    },
    async listContentKeys(networkID) {
      return contentKeys.filter((key) => key.networkID === networkID);
    },
    async saveContentKey(key) {
      contentKeys = contentKeys.filter(
        (candidate) => candidate.networkID !== key.networkID || candidate.epoch !== key.epoch,
      );
      contentKeys.push({ ...key, key: key.key.slice() });
    },
    async removeContentKey(networkID, epoch) {
      contentKeys = contentKeys.filter((key) => key.networkID !== networkID || key.epoch !== epoch);
    },
  };
}

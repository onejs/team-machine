import { parseSignedFleetMembership, type SignedFleetMembershipV1 } from "./fleetRegistry"
import { parsePinnedMachineEncryptionKey, type PinnedMachineEncryptionKeyV1 } from "./machineTrust"
import { normalizeTeamMachineCloudNetworkOrigin } from "../encryption/edgeTransport"

export type BrowserBootstrapAnchorV1 = {
  readonly cloud: {
    readonly version: 2
    readonly origin: string
    readonly networkID: string
    readonly deviceID: string
    readonly pairingUrl: string
    readonly adminIdentityPublicKey: string
  }
  readonly machineEncryptionKey: PinnedMachineEncryptionKeyV1
}

export type BrowserBootstrapMaterialV1 = {
  readonly version: 1
  readonly network_id: string
  readonly nonce: string
  readonly anchor: BrowserBootstrapAnchorV1
  readonly signed_approval: SignedFleetMembershipV1
}

export function encodeBrowserBootstrapMaterial(material: BrowserBootstrapMaterialV1): string {
  const validated = parseBrowserBootstrapMaterial(material)
  const encoded = bytesToBase64URL(new TextEncoder().encode(JSON.stringify(validated)))
  return `${validated.network_id}.${encoded}`
}

export function decodeBrowserBootstrapMaterial(value: string): BrowserBootstrapMaterialV1 {
  const parts = value.split(".")
  if (parts.length !== 2) throw new Error("browser bootstrap secret is not scoped")
  const [networkID, encoded] = parts
  if (!networkID || !encoded) throw new Error("browser bootstrap secret is not scoped")
  let parsed: unknown
  try {
    const bytes = base64URLToBytes(encoded)
    if (bytesToBase64URL(bytes) !== encoded) throw new Error("non-canonical bootstrap encoding")
    parsed = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes))
  } catch {
    throw new Error("browser bootstrap secret is malformed")
  }
  return parseBrowserBootstrapMaterial(parsed, networkID)
}

export function parseBrowserBootstrapMaterial(value: unknown, expectedNetworkID?: string): BrowserBootstrapMaterialV1 {
  const body = exactRecord(value, ["anchor", "network_id", "nonce", "signed_approval", "version"])
  if (
    body.version !== 1 ||
    typeof body.network_id !== "string" ||
    !/^[A-Za-z0-9_-]{1,128}$/.test(body.network_id) ||
    (expectedNetworkID !== undefined && body.network_id !== expectedNetworkID) ||
    typeof body.nonce !== "string" ||
    !/^[A-Za-z0-9_-]{32,128}$/.test(body.nonce)
  ) throw new Error("browser bootstrap material is invalid")
  const anchor = parseBrowserBootstrapAnchor(body.anchor)
  if (anchor.cloud.networkID !== body.network_id) throw new Error("browser bootstrap network mismatch")
  const signedApproval = parseSignedFleetMembership(body.signed_approval)
  if (signedApproval.snapshot.network_id !== body.network_id) throw new Error("browser approval network mismatch")
  return { version: 1, network_id: body.network_id, nonce: body.nonce, anchor, signed_approval: signedApproval }
}

export function parseBrowserBootstrapAnchor(value: unknown): BrowserBootstrapAnchorV1 {
  const body = exactRecord(value, ["cloud", "machineEncryptionKey"])
  const cloud = exactRecord(body.cloud, ["adminIdentityPublicKey", "deviceID", "networkID", "origin", "pairingUrl", "version"])
  if (
    cloud.version !== 2 ||
    typeof cloud.origin !== "string" ||
    typeof cloud.networkID !== "string" ||
    !/^[A-Za-z0-9_-]{1,128}$/.test(cloud.networkID) ||
    typeof cloud.deviceID !== "string" ||
    typeof cloud.pairingUrl !== "string" ||
    typeof cloud.adminIdentityPublicKey !== "string"
  ) throw new Error("browser cloud anchor is invalid")
  const normalized = normalizeTeamMachineCloudNetworkOrigin(cloud.origin)
  if (new URL(cloud.origin).protocol !== "https:" || normalized.origin !== cloud.origin || normalized.networkID !== cloud.networkID) {
    throw new Error("browser cloud origin is not canonical")
  }
  return {
    cloud: {
      version: 2,
      origin: cloud.origin,
      networkID: cloud.networkID,
      deviceID: cloud.deviceID,
      pairingUrl: cloud.pairingUrl,
      adminIdentityPublicKey: cloud.adminIdentityPublicKey,
    },
    machineEncryptionKey: parsePinnedMachineEncryptionKey(body.machineEncryptionKey),
  }
}

function exactRecord(value: unknown, keys: readonly string[]): Record<string, any> {
  if (!isRecord(value) || Object.keys(value).sort().join(",") !== [...keys].sort().join(",")) {
    throw new Error("browser bootstrap material has unexpected fields")
  }
  return value
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function bytesToBase64URL(bytes: Uint8Array): string {
  return btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "")
}

function base64URLToBytes(value: string): Uint8Array {
  if (!/^[A-Za-z0-9_-]+$/.test(value)) throw new Error("invalid bootstrap encoding")
  const padded = value.replaceAll("-", "+").replaceAll("_", "/") + "===".slice((value.length + 3) % 4)
  return Uint8Array.from(atob(padded), (character) => character.charCodeAt(0))
}

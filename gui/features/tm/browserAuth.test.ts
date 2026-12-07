import { describe, expect, test } from "bun:test"
import { consumeBrowserBootstrapFragment, createBrowserBootstrapLink, decodeBrowserBootstrapSecret, encodeBrowserBootstrapSecret, scrubBrowserBootstrapFragment, type BrowserBootstrapMaterialV1 } from "./browserAuth"
import { createEdgeEncryptionEnrollmentTransport } from "./encryption/edgeTransport"
import { createBrowserDeviceMasterKey } from "./encryption/browserDeviceMasterKey"
import { encodeBase64URL } from "./encryption/encoding"
import { fingerprintPublicKey } from "./encryption/enrollmentCrypto"
import { browserEnrollmentLifecycleRouteAllowed, exactSameOrigin, formatBrowserSessionCookie, singleUseClaimAccepted } from "../../server/src/cloud/browser-auth-contract"

describe("hosted browser bootstrap contract", () => {
  test("uses only a fragment and scrubs it before returning the secret", () => {
    const link = createBrowserBootstrapLink("a".repeat(32), "https://cloud.example")
    const url = new URL(link)
    expect(url.search).toBe("")
    expect(url.hash).toContain("tm_bootstrap=")
    let replaced = ""
    const secret = consumeBrowserBootstrapFragment(
      { href: link },
      (_state, _title, next) => { replaced = String(next) },
    )
    expect(secret).toBe("a".repeat(32))
    expect(replaced).toBe("/")
  })

  test("startup scrub is synchronous and leaves no fragment for a render lifecycle", () => {
    const link = createBrowserBootstrapLink("c".repeat(32), "https://cloud.example")
    let replaced = "not-called"
    const secret = scrubBrowserBootstrapFragment(
      { href: link },
      (_state, _title, next) => { replaced = String(next) },
    )
    expect(secret).toBe("c".repeat(32))
    expect(replaced).toBe("/")
  })

  test("does not accept a bootstrap secret in a query string", () => {
    let replaced = ""
    const secret = consumeBrowserBootstrapFragment(
      { href: "https://cloud.example/?tm_bootstrap=" + "b".repeat(32) },
      (_state, _title, next) => { replaced = String(next) },
    )
    expect(secret).toBeUndefined()
    expect(replaced).toBe("")
  })

  test("uses the HttpOnly browser session path without synthesizing a bearer", async () => {
    let seen: RequestInit | undefined
    const transport = createEdgeEncryptionEnrollmentTransport({
      networkOrigin: "https://cloud.example/network-1",
      credentials: "include",
      fetch: (async (_input, init) => {
        seen = init
        return Response.json({
          version: 1,
          network_id: "network-1",
          enrollment_request_id: "request-1",
          recipient_device_id: "browser-1",
          recipient: { version: 1, algorithm: "X25519", public_key: "x", key_fingerprint: "y" },
          current_epoch: null,
          wrapped_epochs: [],
          acknowledged_epochs: [],
          state: "pending",
        })
      }) as typeof fetch,
    })
    await transport.createEnrollment({
      version: 1,
      device_id: "browser-1",
      recipient: { version: 1, algorithm: "X25519", public_key: "x", key_fingerprint: "y" },
    })
    expect(seen?.credentials).toBe("include")
    expect(new Headers(seen?.headers).has("authorization")).toBe(false)
  })

  test("round-trips the mobile-held QR material without trusting Worker response fields", () => {
    const machinePublicKey = new Uint8Array(32).fill(7)
    const machineKeyFingerprint = fingerprintPublicKey(machinePublicKey)
    const adminIdentityPublicKey = btoa(String.fromCharCode(...new Uint8Array(32).fill(1)))
    const signedApproval = {
      version: 1 as const,
      admin_identity_public_key: adminIdentityPublicKey,
      snapshot: {
        version: 1 as const,
        network_id: "network-1",
        revision: 1,
        issued_at_ms: Date.now(),
        admin_machine_id: "machine-1",
        machines: [{
          version: 1 as const,
          state: "active" as const,
          encryption_key: {
            version: 1 as const,
            machine_id: "machine-1",
            public_key: encodeBase64URL(machinePublicKey),
            key_fingerprint: machineKeyFingerprint,
          },
          rotation: null,
        }],
        devices: [],
      },
      signature: btoa(String.fromCharCode(...new Uint8Array(64).fill(2))),
    }
    const secret = encodeBrowserBootstrapSecret({
      version: 1,
      network_id: "network-1",
      nonce: "n".repeat(32),
      anchor: {
        cloud: ({
          version: 2,
          origin: "https://cloud.example/network-1",
          networkID: "network-1",
          deviceID: "phone-1",
          deviceToken: "must-not-be-serialized",
          pairingUrl: "https://machine.example",
          adminIdentityPublicKey,
        } as unknown as BrowserBootstrapMaterialV1["anchor"]["cloud"]),
        machineEncryptionKey: {
          version: 1,
          machine_id: "machine-1",
          public_key: encodeBase64URL(machinePublicKey),
          key_fingerprint: machineKeyFingerprint,
        },
      },
      signed_approval: signedApproval,
    })
    const decoded = decodeBrowserBootstrapSecret(secret)
    expect(decoded.network_id).toBe("network-1")
    expect(decoded.anchor.cloud?.adminIdentityPublicKey).toBe(adminIdentityPublicKey)
    expect("deviceToken" in decoded.anchor.cloud!).toBe(false)
    expect(secret.includes("must-not-be-serialized")).toBe(false)
    expect(secret.startsWith("network-1.")).toBe(true)

    const encoded = secret.slice(secret.indexOf(".") + 1)
    const payload = JSON.parse(atob(encoded.replaceAll("-", "+").replaceAll("_", "/") + "===".slice((encoded.length + 3) % 4))) as Record<string, any>
    payload.anchor.cloud.deviceToken = "forged-bearer"
    const forgedBearer = `network-1.${base64URL(JSON.stringify(payload))}`
    expect(() => decodeBrowserBootstrapSecret(forgedBearer)).toThrow()
    delete payload.anchor.cloud.deviceToken
    payload.extra = true
    const forgedUnknown = `network-1.${base64URL(JSON.stringify(payload))}`
    expect(() => decodeBrowserBootstrapSecret(forgedUnknown)).toThrow()
    delete payload.extra
    payload.anchor.cloud.origin = "https://cloud.example/network-1/"
    const forgedOrigin = `network-1.${base64URL(JSON.stringify(payload))}`
    expect(() => decodeBrowserBootstrapSecret(forgedOrigin)).toThrow()
  })

  test("rejects replay, expiry, and a losing concurrent bootstrap claimant", () => {
    expect(singleUseClaimAccepted(1, 10_000, 9_999)).toBe(true)
    expect(singleUseClaimAccepted(0, 10_000, 9_999)).toBe(false)
    expect(singleUseClaimAccepted(1, 10_000, 10_000)).toBe(false)
  })

  test("requires exact origin and emits hardened cookie flags", () => {
    expect(exactSameOrigin("https://cloud.example", "https://cloud.example")).toBe(true)
    expect(exactSameOrigin(null, "https://cloud.example")).toBe(false)
    expect(exactSameOrigin("https://sibling.example", "https://cloud.example")).toBe(false)
    const cookie = formatBrowserSessionCookie("__Host-tm_session", "opaque", 100)
    expect(cookie).toContain("Secure")
    expect(cookie).toContain("HttpOnly")
    expect(cookie).toContain("SameSite=Strict")
    expect(cookie).toContain("Path=/")
    expect(cookie).not.toContain("Domain=")
  })

  test("only the bound pending lifecycle can finish enrollment", () => {
    const base = {
      requestID: "request-1",
      keyFingerprint: "key-1",
      recipientKeyFingerprint: "key-1",
    }
    expect(browserEnrollmentLifecycleRouteAllowed({ ...base, method: "GET", pathname: "/network-1/encryption/enrollments/request-1" })).toBe(true)
    expect(browserEnrollmentLifecycleRouteAllowed({ ...base, method: "GET", pathname: "/network-1/encryption/enrollments/request-1/wraps/1" })).toBe(true)
    expect(browserEnrollmentLifecycleRouteAllowed({ ...base, method: "POST", pathname: "/network-1/encryption/enrollments/request-1/ack" })).toBe(true)
    expect(browserEnrollmentLifecycleRouteAllowed({ ...base, method: "POST", pathname: "/network-1/encryption/enrollments/request-1" })).toBe(false)
    expect(browserEnrollmentLifecycleRouteAllowed({ ...base, method: "POST", pathname: "/network-1/encryption/enrollments/other/ack" })).toBe(false)
    expect(browserEnrollmentLifecycleRouteAllowed({ ...base, recipientKeyFingerprint: "other", method: "POST", pathname: "/network-1/encryption/enrollments/request-1/ack" })).toBe(false)
  })

  test("browser wrapping key is non-extractable WebCrypto state", async () => {
    const key = await createBrowserDeviceMasterKey()
    expect(key.extractable).toBe(false)
    await expect(crypto.subtle.exportKey("raw", key)).rejects.toThrow()
  })
})

function base64URL(value: string): string {
  return btoa(value).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "")
}

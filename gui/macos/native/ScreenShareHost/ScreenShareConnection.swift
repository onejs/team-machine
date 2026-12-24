import Foundation
import LocalAuthentication
import RoyalVNCKit
import Security

enum ScreenShareConnection {
  static func make(_ endpoint: ScreenShareTunnel.Endpoint, displayLink: Bool, scalesToFit: Bool = false) -> VNCConnection {
    let settings = VNCConnection.Settings(
      isDebugLoggingEnabled: false,
      hostname: endpoint.host,
      port: endpoint.port,
      isShared: true,
      isScalingEnabled: scalesToFit,
      useDisplayLink: displayLink,
      inputMode: .forwardKeyboardShortcutsEvenIfInUseLocally,
      isClipboardRedirectionEnabled: false,
      colorDepth: .depth24Bit,
      frameEncodings: .default
    )
    return VNCConnection(settings: settings)
  }
}

struct ScreenShareCredential: Codable {
  let username: String
  let password: String
}

enum ScreenShareKeychain {
  private static let service = "team-machine.screen-share"

  // the login just typed, for the attempt that follows it: typing it already proved
  // who is there, so that attempt does not ask for touch id or face id as well.
  @MainActor private static var typed: (host: String, credential: ScreenShareCredential)?

  @MainActor static func takeTyped(host: String) -> ScreenShareCredential? {
    defer { typed = nil }
    return typed?.host == host ? typed?.credential : nil
  }

  @MainActor static func keepTyped(host: String, credential: ScreenShareCredential) {
    typed = (host, credential)
  }

  // whether a login is saved, without asking anyone to unlock it.
  static func hasSaved(host: String) -> Bool {
    let context = LAContext()
    context.interactionNotAllowed = true
    var query = item(for: host)
    query[kSecUseAuthenticationContext as String] = context
    return SecItemCopyMatching(query as CFDictionary, nil) != errSecItemNotFound
  }

  // nil only when this host has no saved login; any other keychain failure throws, so it
  // shows as an error instead of asking for the login again.
  static func read(host: String, context: LAContext) throws -> ScreenShareCredential? {
    var query = item(for: host)
    query[kSecReturnData as String] = true
    query[kSecUseAuthenticationContext as String] = context
    var result: AnyObject?
    let status = SecItemCopyMatching(query as CFDictionary, &result)
    if status == errSecItemNotFound { return nil }
    guard status == errSecSuccess, let data = result as? Data else {
      let message = SecCopyErrorMessageString(status, nil) as String? ?? "keychain error \(status)"
      throw NSError(domain: NSOSStatusErrorDomain, code: Int(status), userInfo: [NSLocalizedDescriptionKey: message])
    }
    return try JSONDecoder().decode(ScreenShareCredential.self, from: data)
  }

  static func save(host: String, credential: ScreenShareCredential) throws {
    delete(host: host)
    var error: Unmanaged<CFError>?
    guard let access = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly, .userPresence, &error) else {
      throw error!.takeRetainedValue() as Error
    }
    var query = item(for: host)
    query[kSecAttrAccessControl as String] = access
    query[kSecValueData as String] = try JSONEncoder().encode(credential)
    let status = SecItemAdd(query as CFDictionary, nil)
    guard status == errSecSuccess else {
      let message = SecCopyErrorMessageString(status, nil) as String? ?? "keychain error \(status)"
      throw NSError(domain: NSOSStatusErrorDomain, code: Int(status), userInfo: [NSLocalizedDescriptionKey: message])
    }
  }

  static func delete(host: String) {
    SecItemDelete(item(for: host) as CFDictionary)
  }

  private static func item(for host: String) -> [String: Any] {
    [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: service,
      kSecAttrAccount as String: host,
      kSecUseDataProtectionKeychain as String: true,
    ]
  }
}

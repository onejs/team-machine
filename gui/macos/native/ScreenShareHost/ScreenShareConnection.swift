import Foundation
import LocalAuthentication
import RoyalVNCKit
import Security

enum ScreenShareConnection {
  static func resolve(_ name: String) -> String? {
    var hints = addrinfo()
    hints.ai_flags = AI_DEFAULT
    hints.ai_family = AF_UNSPEC
    hints.ai_socktype = SOCK_STREAM
    var list: UnsafeMutablePointer<addrinfo>?
    guard getaddrinfo(name, nil, &hints, &list) == 0, let first = list else { return nil }
    defer { freeaddrinfo(list) }
    var buffer = [CChar](repeating: 0, count: Int(NI_MAXHOST))
    guard getnameinfo(first.pointee.ai_addr, first.pointee.ai_addrlen, &buffer, socklen_t(buffer.count), nil, 0, NI_NUMERICHOST) == 0 else { return nil }
    return String(cString: buffer)
  }

  static func make(address: String, displayLink: Bool, scalesToFit: Bool = false) -> VNCConnection {
    let settings = VNCConnection.Settings(
      isDebugLoggingEnabled: false,
      hostname: address,
      port: 5900,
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

  static func read(host: String, context: LAContext) -> ScreenShareCredential? {
    var query = item(for: host)
    query[kSecReturnData as String] = true
    query[kSecUseAuthenticationContext as String] = context
    var result: AnyObject?
    guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess, let data = result as? Data else { return nil }
    return try? JSONDecoder().decode(ScreenShareCredential.self, from: data)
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

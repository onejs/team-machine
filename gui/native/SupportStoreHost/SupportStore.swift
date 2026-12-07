import Foundation
import StoreKit

struct SupportProduct: Codable {
  let id: String
  let displayName: String
  let description: String
  let displayPrice: String
}

struct SupportEntitlement: Codable {
  let active: Bool
  let originalTransactionId: String
  let expiresAt: Double
  let jws: String
}

enum SupportStoreError: LocalizedError {
  case unknownProduct(String)
  case unverified

  var errorDescription: String? {
    switch self {
    case .unknownProduct(let id): "The App Store has no product \(id)."
    case .unverified: "The App Store could not verify this purchase."
    }
  }
}

// StoreKit 2 for the Support subscription; the JWS goes to our fulfillment worker as proof.
@MainActor final class SupportStore: PeachModule {
  private var entitlementHandler: ((SupportEntitlement) -> Void)?
  private var updates: Task<Void, Never>?
  private let testSession: NSObject? = SupportStore.startTestSession()

  init() {}

  deinit { updates?.cancel() }

  func onEntitlement(_ handler: @escaping (SupportEntitlement) -> Void) {
    entitlementHandler = handler
    guard updates == nil else { return }
    updates = Task { [weak self] in
      for await result in Transaction.updates {
        guard case .verified(let transaction) = result else { continue }
        await transaction.finish()
        let entitlement = await Self.current(transaction.productID)
        self?.entitlementHandler?(entitlement)
      }
    }
  }

  func product(_ id: String) async throws -> SupportProduct {
    let product = try await Self.storeProduct(id)
    return SupportProduct(
      id: product.id,
      displayName: product.displayName,
      description: product.description,
      displayPrice: product.displayPrice
    )
  }

  func entitlement(_ id: String) async -> SupportEntitlement {
    await Self.current(id)
  }

  // a cancelled or pending (Ask to Buy) purchase returns the unchanged entitlement.
  func purchase(_ id: String) async throws -> SupportEntitlement {
    let product = try await Self.storeProduct(id)
    if case .success(let result) = try await product.purchase() {
      guard case .verified(let transaction) = result else { throw SupportStoreError.unverified }
      await transaction.finish()
    }
    return await Self.current(id)
  }

  func restore(_ id: String) async throws -> SupportEntitlement {
    try await AppStore.sync()
    return await Self.current(id)
  }

  private static func storeProduct(_ id: String) async throws -> Product {
    guard let product = try await Product.products(for: [id]).first else {
      throw SupportStoreError.unknownProduct(id)
    }
    return product
  }

  private static func current(_ id: String) async -> SupportEntitlement {
    for await result in Transaction.currentEntitlements {
      guard case .verified(let transaction) = result, transaction.productID == id,
        transaction.revocationDate == nil
      else { continue }
      let expires = transaction.expirationDate
      if let expires, expires < Date() { continue }
      return SupportEntitlement(
        active: true,
        originalTransactionId: String(transaction.originalID),
        expiresAt: (expires?.timeIntervalSince1970 ?? 0) * 1000,
        jws: result.jwsRepresentation
      )
    }
    return SupportEntitlement(active: false, originalTransactionId: "", expiresAt: 0, jws: "")
  }

  // local StoreKit testing outside Xcode: TM_STOREKIT_CONFIG names a .storekit file and
  // StoreKitTest is loaded from the developer frameworks, so shipped builds never link it.
  private static func startTestSession() -> NSObject? {
    guard let path = ProcessInfo.processInfo.environment["TM_STOREKIT_CONFIG"] else { return nil }
    #if os(macOS)
      let xcode = "/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/Library/Frameworks"
      let storeKitTest = xcode
    #else
      let xcode = "/Applications/Xcode.app/Contents/Developer/Platforms/iPhoneSimulator.platform/Developer/Library/Frameworks"
      let storeKitTest = "/Developer/Library/Frameworks"
    #endif
    // SKTestSession reads its bundle through XCTest, so XCTest loads first.
    guard dlopen("\(xcode)/XCTest.framework/XCTest", RTLD_NOW) != nil,
      dlopen("\(storeKitTest)/StoreKitTest.framework/StoreKitTest", RTLD_NOW) != nil,
      let sessionClass = NSClassFromString("SKTestSession") as? NSObject.Type
    else {
      NSLog("SupportStore: StoreKitTest unavailable: %@", String(cString: dlerror()))
      return nil
    }
    // alloc hands over +1 and init consumes it and returns +1, so ARC stays out until the result.
    typealias Initialize = @convention(c) (
      Unmanaged<AnyObject>, Selector, NSURL, AutoreleasingUnsafeMutablePointer<NSError?>
    ) -> Unmanaged<NSObject>?
    let selector = NSSelectorFromString("initWithContentsOfURL:error:")
    let initialize = unsafeBitCast(class_getMethodImplementation(sessionClass, selector), to: Initialize.self)
    var error: NSError?
    guard
      let allocated = sessionClass.perform(NSSelectorFromString("alloc")),
      let session = initialize(allocated, selector, NSURL(fileURLWithPath: path), &error)?.takeRetainedValue()
    else {
      NSLog("SupportStore: StoreKit test session failed: %@", error?.localizedDescription ?? "unknown")
      return nil
    }
    session.setValue(true, forKey: "disableDialogs")
    if ProcessInfo.processInfo.environment["TM_STOREKIT_RESET"] == "1" {
      session.perform(NSSelectorFromString("clearTransactions"))
    }
    // records a purchase in the test environment, as an XCTest would, without the sandbox sign-in sheet.
    if let product = ProcessInfo.processInfo.environment["TM_STOREKIT_BUY"] {
      session.perform(NSSelectorFromString("buyProductWithIdentifier:error:"), with: product, with: nil)
    }
    return session
  }
}

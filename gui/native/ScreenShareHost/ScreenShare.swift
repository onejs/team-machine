import SwiftUI

@MainActor private let screens = NSMapTable<NSString, ScreenShareView>.strongToWeakObjects()

@MainActor final class ScreenShareCommands: PeachModule {
  init() {}

  func toggleKeyboard(_ id: String) { screens.object(forKey: id as NSString)?.toggleKeyboard() }
  func toggleZoom(_ id: String) { screens.object(forKey: id as NSString)?.toggleZoom() }
  func saveCredential(_ host: String, _ username: String, _ password: String) throws {
    try ScreenShareKeychain.save(host: host, credential: ScreenShareCredential(username: username, password: password))
  }
  func forgetCredential(_ host: String) { ScreenShareKeychain.delete(host: host) }
}

public struct ScreenShare: View {
  let instanceId: String
  let host: String
  let tunnelURL: String
  let attempt: Int
  let pointerMode: String
  let onStatus: (String, String?) -> Void
  let onZoom: (Bool) -> Void

  public var body: some View { ScreenSurface(props: self) }
}

private struct ScreenSurface: UIViewRepresentable {
  let props: ScreenShare

  func makeCoordinator() -> String { props.instanceId }

  func makeUIView(context: Context) -> ScreenShareView {
    let view = ScreenShareView(frame: .zero)
    screens.setObject(view, forKey: props.instanceId as NSString)
    return view
  }

  func updateUIView(_ view: ScreenShareView, context: Context) {
    view.onStatus = props.onStatus
    view.onZoom = props.onZoom
    view.setPointerMode(props.pointerMode)
    view.setTunnelURL(props.tunnelURL)
    view.setHost(props.host)
    view.setAttempt(props.attempt)
  }

  static func dismantleUIView(_ view: ScreenShareView, coordinator: String) {
    screens.removeObject(forKey: coordinator as NSString)
    view.onStatus = nil
    view.onZoom = nil
    view.setHost("")
  }
}

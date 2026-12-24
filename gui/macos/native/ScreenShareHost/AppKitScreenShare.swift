#if os(macOS)
import AppKit
import LocalAuthentication
import RoyalVNCKit

final class ScreenShareView: NSView, VNCConnectionDelegate {
  var onStatus: ((String, String?) -> Void)?
  var onZoom: ((Bool) -> Void)?

  private var host = ""
  private var tunnelURL = ""
  private var address = ""
  private var route = ""
  private var tunnel: ScreenShareTunnel?
  private var attempt = 0
  private var authentication: LAContext?
  private var credential: ScreenShareCredential?
  private var connection: VNCConnection?
  private var framebufferView: VNCCAFramebufferView?
  private var showingPicture = false
  private let scrollView = NSScrollView()

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
    layer?.backgroundColor = NSColor.black.cgColor
    scrollView.frame = bounds
    scrollView.autoresizingMask = [.width, .height]
    scrollView.drawsBackground = false
    scrollView.allowsMagnification = true
    scrollView.minMagnification = 1
    scrollView.maxMagnification = 3
    scrollView.autohidesScrollers = true
    addSubview(scrollView)
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

  override func viewDidMoveToWindow() {
    super.viewDidMoveToWindow()
    restart()
  }

  override func layout() {
    super.layout()
    framebufferView?.frame = NSRect(origin: .zero, size: bounds.size)
  }

  func configure(host: String, address: String, tunnelURL: String, attempt: Int) {
    self.address = address
    self.tunnelURL = tunnelURL
    guard host != self.host || attempt != self.attempt else { return }
    self.host = host
    self.attempt = attempt
    restart()
  }

  func toggleKeyboard() {
    guard let window, let framebufferView else { return }
    window.makeFirstResponder(window.firstResponder === framebufferView ? nil : framebufferView)
  }

  func toggleZoom() {
    guard showingPicture else { return }
    let zoomed = scrollView.magnification == 1
    scrollView.setMagnification(zoomed ? 3 : 1, centeredAt: CGPoint(x: bounds.midX, y: bounds.midY))
    onZoom?(zoomed)
  }

  private func restart() {
    disconnect()
    guard window != nil, !host.isEmpty else { return }
    let target = host
    let context = LAContext()
    authentication = context
    if let typed = ScreenShareKeychain.takeTyped(host: target) {
      credential = typed
      onStatus?("connecting", nil)
      return connect(context: context)
    }
    guard ScreenShareKeychain.hasSaved(host: target) else {
      onStatus?("needsCredential", nil)
      return
    }
    onStatus?("authenticating", nil)
    context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: "Show the screen of \(target)") { [weak self] ok, error in
      DispatchQueue.main.async {
        guard let self, self.authentication === context else { return }
        guard ok else {
          self.onStatus?("locked", error?.localizedDescription)
          return
        }
        let stored: ScreenShareCredential?
        do {
          stored = try ScreenShareKeychain.read(host: target, context: context)
        } catch {
          self.onStatus?("error", "Could not read the saved login: \(error.localizedDescription)")
          return
        }
        guard let credential = stored else {
          self.onStatus?("needsCredential", nil)
          return
        }
        self.credential = credential
        self.onStatus?("connecting", nil)
        self.connect(context: context)
      }
    }
  }

  private func connect(context: LAContext) {
    guard let url = URL(string: tunnelURL) else {
      onStatus?("error", "Not connected to Team Machine.")
      return
    }
    let tunnel = ScreenShareTunnel(url: url, address: address)
    self.tunnel = tunnel
    tunnel.open { [weak self] result in
      guard let self, self.tunnel === tunnel, self.authentication === context else { return }
      switch result {
      case .success(let endpoint):
        self.route = endpoint.route
        let connection = ScreenShareConnection.make(endpoint, displayLink: false, scalesToFit: true)
        self.connection = connection
        connection.delegate = self
        connection.connect()
      case .failure(let failure):
        self.disconnect()
        self.onStatus?(failure.status, failure.message)
      }
    }
  }

  private func disconnect() {
    authentication?.invalidate()
    authentication = nil
    connection?.delegate = nil
    connection?.disconnect()
    connection = nil
    tunnel?.close()
    tunnel = nil
    credential = nil
    showingPicture = false
    scrollView.documentView = nil
    framebufferView = nil
    scrollView.magnification = 1
  }

  func connection(_ connection: VNCConnection, stateDidChange state: VNCConnection.ConnectionState) {
    DispatchQueue.main.async { [weak self] in
      guard let self, connection === self.connection else { return }
      switch state.status {
      case .connecting:
        self.onStatus?("connecting", nil)
      case .connected:
        self.onStatus?("connecting", "Signed in. Waiting for the picture.")
      case .disconnecting:
        break
      case .disconnected:
        self.disconnect()
        if let error = state.error as? VNCError, error.isAuthenticationError {
          self.onStatus?("error", "\(self.host) did not accept this login. Check the account name and password.")
        } else if let error = state.error {
          self.onStatus?("error", error.localizedDescription)
        } else {
          self.onStatus?("disconnected", nil)
        }
      @unknown default:
        break
      }
    }
  }

  func connection(_ connection: VNCConnection, credentialFor type: VNCAuthenticationType, completion: @escaping (VNCCredential?) -> Void) {
    DispatchQueue.main.async { [weak self] in
      guard let self, connection === self.connection, type.requiresUsername, let credential = self.credential else {
        completion(nil)
        return
      }
      completion(VNCUsernamePasswordCredential(username: credential.username, password: credential.password))
    }
  }

  func connection(_ connection: VNCConnection, didCreateFramebuffer framebuffer: VNCFramebuffer) {
    installFramebuffer(framebuffer, connection: connection)
  }

  func connection(_ connection: VNCConnection, didResizeFramebuffer framebuffer: VNCFramebuffer) {
    installFramebuffer(framebuffer, connection: connection)
  }

  func connection(_ connection: VNCConnection, didUpdateFramebuffer framebuffer: VNCFramebuffer,
                  x: UInt16, y: UInt16, width: UInt16, height: UInt16) {
    DispatchQueue.main.async { [weak self] in
      guard let self, connection === self.connection, let view = self.framebufferView else { return }
      view.connection(connection, didUpdateFramebuffer: framebuffer, x: x, y: y, width: width, height: height)
      if !self.showingPicture {
        self.showingPicture = true
        self.onStatus?("connected", self.route)
      }
    }
  }

  func connection(_ connection: VNCConnection, didUpdateCursor cursor: VNCCursor) {
    DispatchQueue.main.async { [weak self] in
      guard let self, connection === self.connection else { return }
      self.framebufferView?.connection(connection, didUpdateCursor: cursor)
    }
  }

  private func installFramebuffer(_ framebuffer: VNCFramebuffer, connection: VNCConnection) {
    DispatchQueue.main.async { [weak self] in
      guard let self, connection === self.connection else { return }
      let view = VNCCAFramebufferView(frame: NSRect(origin: .zero, size: self.bounds.size),
        framebuffer: framebuffer, connection: connection, connectionDelegate: self)
      connection.delegate = self
      view.setAccessibilityElement(true)
      view.setAccessibilityLabel("Screen sharing")
      self.scrollView.documentView = view
      self.framebufferView = view
    }
  }
}
#endif

import LocalAuthentication
import RoyalVNCKit
import UIKit

// a fleet mac's screen over apple screen sharing (rfb on 5900), reached directly or
// through the fleet daemon this app is connected to. every connect passes face id first, and the
// mac account login it signs in with lives in the keychain behind that same check, so
// a stolen unlocked phone still cannot open a screen. the login goes to the mac
// through apple's own account authentication (rfb security type 30), never the short
// legacy vnc password.
public final class ScreenShareView: UIView, VNCConnectionDelegate, UIScrollViewDelegate, UIKeyInput {
  public var onStatus: ((String, String?) -> Void)?
  public var onZoom: ((Bool) -> Void)?

  private var host = ""
  // the daemon socket that carries this mac's screen; the host label keys the saved
  // login and names the machine.
  private var tunnelURL = ""
  private var address = ""
  private var route = ""
  private var tunnel: ScreenShareTunnel?
  private var attempt = 0
  private var connection: VNCConnection?
  private var credential: ScreenShareCredential?
  private let scrollView = UIScrollView()
  private let imageView = UIImageView()
  private var framebufferSize = CGSize.zero
  private var userZoomed = false
  // "connected" waits for the first picture: a login the mac accepts can
  // still deliver nothing, and that must not read as a black screen.
  private var showingPicture = false
  private var renderPending = false
  private var changedFramebuffer: VNCFramebuffer?
  private let pictureQueue = DispatchQueue(label: "team-machine.screen-share.picture", qos: .userInitiated)
  private var dragging = false
  // trackpad mode moves the mac's pointer by the finger's motion from anywhere on
  // the phone and clicks where the pointer is; touch mode clicks under the finger.
  private var trackpad = true
  // the mac sends its pointer as a separate shape (rfb cursor pseudo-encoding)
  // and leaves it out of the framebuffer, so the phone draws it.
  private var pointer = CGPoint.zero
  // a plain view: fabric masks a clipping view's direct image-view children to
  // their size when it lays out, which was zero, so an image view never shows.
  private let pointerView = UIView()
  private var pointerHotspot = CGPoint(x: 4, y: 2)
  private var pointerSize = CGSize(width: 24, height: 24)
  private var lastDragLocation = CGPoint.zero
  private var zoomed = false
  private var fittedBounds = CGSize.zero
  private let haptics = UIImpactFeedbackGenerator(style: .light)

  public override init(frame: CGRect) {
    super.init(frame: frame)
    backgroundColor = .black
    clipsToBounds = true
    // two fingers move and zoom the local view; one finger belongs to the mac.
    scrollView.delegate = self
    scrollView.minimumZoomScale = 1
    scrollView.maximumZoomScale = 1
    scrollView.panGestureRecognizer.minimumNumberOfTouches = 2
    scrollView.showsVerticalScrollIndicator = false
    scrollView.showsHorizontalScrollIndicator = false
    scrollView.contentInsetAdjustmentBehavior = .never
    addSubview(scrollView)
    imageView.contentMode = .scaleToFill
    scrollView.addSubview(imageView)
    if let arrow = UIImage(systemName: "cursorarrow", withConfiguration: UIImage.SymbolConfiguration(pointSize: 20, weight: .regular))?
      .applyingSymbolConfiguration(UIImage.SymbolConfiguration(paletteColors: [.white, .black])) {
      pointerView.layer.contents = UIGraphicsImageRenderer(size: arrow.size).image { _ in arrow.draw(at: .zero) }.cgImage
      pointerSize = arrow.size
    }
    pointerView.layer.contentsGravity = .resize
    pointerView.isUserInteractionEnabled = false
    pointerView.isHidden = true
    pointerView.layer.shadowColor = UIColor.black.cgColor
    pointerView.layer.shadowOpacity = 0.35
    pointerView.layer.shadowRadius = 1.5
    pointerView.layer.shadowOffset = CGSize(width: 0, height: 1)
    addSubview(pointerView)

    // the recognizers sit on the whole view so the letterbox bars work as
    // trackpad too.
    let tap = UITapGestureRecognizer(target: self, action: #selector(handleTap(_:)))
    let doubleTap = UITapGestureRecognizer(target: self, action: #selector(handleDoubleTap(_:)))
    doubleTap.numberOfTapsRequired = 2
    tap.require(toFail: doubleTap)
    let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap(_:)))
    twoFingerTap.numberOfTouchesRequired = 2
    let press = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
    press.minimumPressDuration = 0.35
    let drag = UIPanGestureRecognizer(target: self, action: #selector(handleDrag(_:)))
    drag.maximumNumberOfTouches = 1
    for recognizer in [tap, doubleTap, twoFingerTap, press, drag] { addGestureRecognizer(recognizer) }
  }

  public required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

  public func setPointerMode(_ mode: String) {
    trackpad = mode != "touch"
  }

  // fit when zoomed in; otherwise zoom in around the pointer.
  public func toggleZoom() {
    guard framebufferSize.width > 0 else { return }
    if zoomed {
      scrollView.setZoomScale(scrollView.minimumZoomScale, animated: true)
      return
    }
    userZoomed = true
    let scale = min(scrollView.minimumZoomScale * 3, scrollView.maximumZoomScale)
    let size = CGSize(width: bounds.width / scale, height: bounds.height / scale)
    scrollView.zoom(to: CGRect(x: pointer.x - size.width / 2, y: pointer.y - size.height / 2, width: size.width, height: size.height), animated: true)
  }

  public func setRoutes(address: String, tunnelURL: String) {
    self.address = address
    self.tunnelURL = tunnelURL
  }

  public func setHost(_ next: String) {
    guard next != host else { return }
    host = next
    restart()
  }

  // js bumps this after saving a login, to try again with it.
  public func setAttempt(_ next: Int) {
    guard next != attempt else { return }
    attempt = next
    restart()
  }

  public override func didMoveToWindow() {
    super.didMoveToWindow()
    if window == nil { disconnect() } else if connection == nil { restart() }
  }

  public override func layoutSubviews() {
    super.layoutSubviews()
    scrollView.frame = bounds
    // the pointer resizing with zoom lays this view out again; refitting then
    // would reset a pinch in progress.
    if bounds.size != fittedBounds { fitFramebuffer() }
    placePointer()
  }

  private func restart() {
    disconnect()
    guard window != nil, !host.isEmpty else { return }
    let target = host
    if let typed = ScreenShareKeychain.takeTyped(host: target) {
      credential = typed
      return connect(to: target)
    }
    guard ScreenShareKeychain.hasSaved(host: target) else { return emit("needsCredential") }
    emit("authenticating")
    let context = LAContext()
    context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: "Show the screen of \(target)") { ok, error in
      DispatchQueue.main.async {
        guard self.host == target, self.window != nil else { return }
        guard ok else {
          self.emit("locked", message: error?.localizedDescription ?? "Authentication failed")
          return
        }
        let stored: ScreenShareCredential?
        do {
          stored = try ScreenShareKeychain.read(host: target, context: context)
        } catch {
          self.emit("error", message: "Could not read the saved login: \(error.localizedDescription)")
          return
        }
        guard let stored else {
          self.emit("needsCredential")
          return
        }
        self.credential = stored
        self.connect(to: target)
      }
    }
  }

  private func connect(to target: String) {
    emit("connecting")
    guard let url = URL(string: tunnelURL) else {
      emit("error", message: "Not connected to Team Machine.")
      return
    }
    let tunnel = ScreenShareTunnel(url: url, address: address)
    self.tunnel = tunnel
    tunnel.open { result in
      guard self.tunnel === tunnel else { return }
      switch result {
      case .success(let endpoint):
        self.route = endpoint.route
        self.open(endpoint)
      case .failure(let failure):
        self.tunnel = nil
        self.emit(failure.status, message: failure.message)
      }
    }
  }

  private func open(_ endpoint: ScreenShareTunnel.Endpoint) {
    let settings = VNCConnection.Settings(
      isDebugLoggingEnabled: false,
      hostname: endpoint.host,
      port: endpoint.port,
      isShared: true,
      isScalingEnabled: false,
      useDisplayLink: false,
      inputMode: .forwardKeyboardShortcutsEvenIfInUseLocally,
      isClipboardRedirectionEnabled: false,
      colorDepth: .depth24Bit,
      frameEncodings: .default
    )
    let next = VNCConnection(settings: settings)
    next.delegate = self
    connection = next
    showingPicture = false
    next.connect()
  }

  private func disconnect() {
    resignFirstResponder()
    connection?.disconnect()
    connection = nil
    tunnel?.close()
    tunnel = nil
    credential = nil
  }

  private func emit(_ status: String, message: String? = nil) {
    onStatus?(status, message)
  }

  // MARK: connection

  public func connection(_ connection: VNCConnection, stateDidChange connectionState: VNCConnection.ConnectionState) {
    DispatchQueue.main.async {
      guard connection === self.connection else { return }
      switch connectionState.status {
      case .connecting: self.emit("connecting")
      case .connected: self.emit("connecting", message: "Signed in. Waiting for the picture.")
      case .disconnecting: break
      case .disconnected:
        self.connection = nil
        switch connectionState.error {
        case let error as VNCError where error.isAuthenticationError:
          self.emit("error", message: "\(self.host) did not accept this login. Check the account name and password.")
        case let error as VNCError where !error.shouldDisplayToUser:
          self.emit("disconnected")
        case let error?:
          self.emit("error", message: error.localizedDescription)
        case nil:
          self.emit("disconnected")
        }
      @unknown default: break
      }
    }
  }

  public func connection(_ connection: VNCConnection, credentialFor authenticationType: VNCAuthenticationType, completion: @escaping (VNCCredential?) -> Void) {
    DispatchQueue.main.async {
      guard let credential = self.credential else { return completion(nil) }
      if authenticationType.requiresUsername {
        completion(VNCUsernamePasswordCredential(username: credential.username, password: credential.password))
      } else if authenticationType.requiresPassword {
        completion(VNCPasswordCredential(password: credential.password))
      } else {
        completion(nil)
      }
    }
  }

  public func connection(_ connection: VNCConnection, didCreateFramebuffer framebuffer: VNCFramebuffer) {
    resize(to: framebuffer)
  }

  public func connection(_ connection: VNCConnection, didResizeFramebuffer framebuffer: VNCFramebuffer) {
    resize(to: framebuffer)
  }

  public func connection(_ connection: VNCConnection, didUpdateFramebuffer framebuffer: VNCFramebuffer, x: UInt16, y: UInt16, width: UInt16, height: UInt16) {
    // updates arrive per rectangle, often many per frame; one picture of the whole
    // framebuffer is made at a time, and changes during it start the next.
    DispatchQueue.main.async {
      guard connection === self.connection else { return }
      self.changedFramebuffer = framebuffer
      self.drawChanges()
    }
  }

  private func drawChanges() {
    guard !renderPending, let connection, let framebuffer = changedFramebuffer else { return }
    changedFramebuffer = nil
    renderPending = true
    pictureQueue.async {
      let image = Self.picture(of: framebuffer)
      DispatchQueue.main.async {
        self.renderPending = false
        if connection === self.connection, let image {
          self.imageView.image = image
          if !self.showingPicture {
            self.showingPicture = true
            self.emit("connected", message: self.route)
          }
        }
        self.drawChanges()
      }
    }
  }

  // the library's own cgImage goes through core image, which reloads its shader archives
  // from disk for every picture. the framebuffer is already plain 32-bit bgra.
  private nonisolated static func picture(of framebuffer: VNCFramebuffer) -> UIImage? {
    let width = Int(framebuffer.size.width)
    let height = Int(framebuffer.size.height)
    guard width > 0, height > 0 else { return nil }
    return CGContext(
      data: framebuffer.surfaceAddress,
      width: width,
      height: height,
      bitsPerComponent: 8,
      bytesPerRow: framebuffer.surfaceByteCount / height,
      space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
    )?.makeImage().flatMap { UIImage(cgImage: $0).preparingForDisplay() }
  }

  public func connection(_ connection: VNCConnection, didUpdateCursor cursor: VNCCursor) {
    let image = cursor.isEmpty ? nil : cursor.cgImage
    let size = cursor.cgSize
    let hotspot = cursor.cgHotspot
    DispatchQueue.main.async {
      guard connection === self.connection else { return }
      // an empty shape is the mac hiding its pointer (typing, a full screen
      // video); trackpad mode still needs something to aim with.
      guard let image else {
        self.pointerView.alpha = self.trackpad ? 0.6 : 0
        return
      }
      self.pointerView.alpha = 1
      self.pointerView.layer.contents = image
      self.pointerSize = size
      self.pointerHotspot = hotspot
      self.placePointer()
    }
  }

  private func resize(to framebuffer: VNCFramebuffer) {
    let size = CGSize(width: CGFloat(framebuffer.size.width), height: CGFloat(framebuffer.size.height))
    DispatchQueue.main.async {
      self.framebufferSize = size
      self.userZoomed = false
      self.pointer = CGPoint(x: size.width / 2, y: size.height / 2)
      self.fitFramebuffer()
      self.pointerView.isHidden = false
      self.placePointer()
    }
  }

  // the image keeps the framebuffer's pixel size and the scroll view zooms it, so
  // a touch in the image is already in the mac's coordinates.
  private func fitFramebuffer() {
    guard framebufferSize.width > 0, bounds.width > 0 else { return }
    fittedBounds = bounds.size
    let fit = min(bounds.width / framebufferSize.width, bounds.height / framebufferSize.height)
    let current = scrollView.zoomScale
    scrollView.zoomScale = 1
    imageView.frame = CGRect(origin: .zero, size: framebufferSize)
    scrollView.contentSize = framebufferSize
    scrollView.minimumZoomScale = fit
    scrollView.maximumZoomScale = max(fit * 6, 1)
    // a new framebuffer opens fitted to the view; a later layout keeps the
    // user's own zoom.
    scrollView.zoomScale = userZoomed ? max(current, fit) : fit
    centerFramebuffer()
  }

  private func centerFramebuffer() {
    let content = imageView.frame.size
    scrollView.contentInset = UIEdgeInsets(
      top: max(0, (bounds.height - content.height) / 2),
      left: max(0, (bounds.width - content.width) / 2),
      bottom: 0,
      right: 0
    )
  }

  public func viewForZooming(in scrollView: UIScrollView) -> UIView? { imageView }
  public func scrollViewDidScroll(_ scrollView: UIScrollView) { placePointer() }
  public func scrollViewWillBeginZooming(_ scrollView: UIScrollView, with view: UIView?) { userZoomed = true }
  public func scrollViewDidZoom(_ scrollView: UIScrollView) {
    centerFramebuffer()
    placePointer()
    let next = scrollView.zoomScale > scrollView.minimumZoomScale * 1.05
    guard next != zoomed else { return }
    zoomed = next
    onZoom?(next)
  }

  // the pointer follows the zoom between 22 and 40 points tall, so it stays
  // visible on a fitted screen and never covers what it points at.
  private func placePointer() {
    guard framebufferSize.width > 0, pointerSize.height > 0 else { return }
    let at = imageView.convert(pointer, to: self)
    let height = min(max(pointerSize.height * scrollView.zoomScale, 22), 40)
    let scale = height / pointerSize.height
    pointerView.frame = CGRect(
      x: at.x - pointerHotspot.x * scale,
      y: at.y - pointerHotspot.y * scale,
      width: pointerSize.width * scale,
      height: height
    )
  }

  // when zoomed in, the view slides to keep the pointer clear of the edges, so
  // moving the pointer is also how you look around.
  private func followPointer() {
    let at = imageView.convert(pointer, to: scrollView)
    let visible = scrollView.bounds.inset(by: UIEdgeInsets(
      top: safeAreaInsets.top + 64,
      left: 36,
      bottom: safeAreaInsets.bottom + 36,
      right: 36
    ))
    var offset = scrollView.contentOffset
    if at.x < visible.minX { offset.x -= visible.minX - at.x }
    if at.x > visible.maxX { offset.x += at.x - visible.maxX }
    if at.y < visible.minY { offset.y -= visible.minY - at.y }
    if at.y > visible.maxY { offset.y += at.y - visible.maxY }
    let inset = scrollView.contentInset
    let size = scrollView.contentSize
    offset.x = min(max(offset.x, -inset.left), max(-inset.left, size.width + inset.right - scrollView.bounds.width))
    offset.y = min(max(offset.y, -inset.top), max(-inset.top, size.height + inset.bottom - scrollView.bounds.height))
    if offset != scrollView.contentOffset { scrollView.contentOffset = offset }
  }

  // MARK: input

  private var macPointer: (UInt16, UInt16) { (UInt16(pointer.x), UInt16(pointer.y)) }

  private func clamp(_ location: CGPoint) -> CGPoint {
    CGPoint(x: min(max(location.x, 0), framebufferSize.width - 1), y: min(max(location.y, 0), framebufferSize.height - 1))
  }

  // trackpad mode answers with the pointer; touch mode moves it under the finger,
  // and ignores touches off the picture.
  private func point(_ recognizer: UIGestureRecognizer) -> (UInt16, UInt16)? {
    guard framebufferSize.width > 0 else { return nil }
    if !trackpad {
      let location = recognizer.location(in: imageView)
      guard imageView.bounds.insetBy(dx: -24, dy: -24).contains(location) else { return nil }
      pointer = clamp(location)
      placePointer()
    }
    return macPointer
  }

  // a slow finger moves the pointer as far as it moves on the glass; a quick
  // flick goes up to 2.5 times further, so one swipe crosses the screen.
  private func movePointer(by delta: CGPoint, speed: CGFloat) {
    guard let connection, framebufferSize.width > 0 else { return }
    let gain = (1 + min(max((speed - 250) / 900, 0), 1.5)) / scrollView.zoomScale
    pointer = clamp(CGPoint(x: pointer.x + delta.x * gain, y: pointer.y + delta.y * gain))
    connection.mouseMove(x: macPointer.0, y: macPointer.1)
    followPointer()
    placePointer()
  }

  // a pointer the user panned out of view comes back to the middle of the view
  // before it moves, rather than steering the view away.
  private func bringPointerIntoView() {
    let visible = convert(bounds, to: imageView)
    guard !visible.contains(pointer) else { return }
    pointer = clamp(CGPoint(x: visible.midX, y: visible.midY))
    placePointer()
  }

  private func click(_ button: VNCMouseButton, at point: (UInt16, UInt16), count: Int = 1) {
    guard let connection else { return }
    connection.mouseMove(x: point.0, y: point.1)
    for _ in 0..<count {
      connection.mouseButtonDown(button, x: point.0, y: point.1)
      connection.mouseButtonUp(button, x: point.0, y: point.1)
    }
  }

  @objc private func handleTap(_ recognizer: UITapGestureRecognizer) {
    guard let at = point(recognizer) else { return }
    if trackpad { haptics.impactOccurred() }
    click(.left, at: at)
  }

  @objc private func handleDoubleTap(_ recognizer: UITapGestureRecognizer) {
    guard let at = point(recognizer) else { return }
    if trackpad { haptics.impactOccurred() }
    click(.left, at: at, count: 2)
  }

  @objc private func handleTwoFingerTap(_ recognizer: UITapGestureRecognizer) {
    guard let at = point(recognizer) else { return }
    haptics.impactOccurred()
    click(.right, at: at)
  }

  // touch mode right-clicks; trackpad mode holds the button down and the same
  // finger then drags, as a press and drag on a laptop trackpad does.
  @objc private func handleLongPress(_ recognizer: UILongPressGestureRecognizer) {
    guard trackpad else {
      guard recognizer.state == .began, let at = point(recognizer) else { return }
      click(.right, at: at)
      return
    }
    guard let connection, framebufferSize.width > 0 else { return }
    let location = recognizer.location(in: self)
    switch recognizer.state {
    case .began:
      bringPointerIntoView()
      dragging = true
      lastDragLocation = location
      UIImpactFeedbackGenerator(style: .medium).impactOccurred()
      connection.mouseButtonDown(.left, x: macPointer.0, y: macPointer.1)
    case .changed:
      movePointer(by: CGPoint(x: location.x - lastDragLocation.x, y: location.y - lastDragLocation.y), speed: 0)
      lastDragLocation = location
    default:
      guard dragging else { return }
      dragging = false
      connection.mouseButtonUp(.left, x: macPointer.0, y: macPointer.1)
    }
  }

  @objc private func handleDrag(_ recognizer: UIPanGestureRecognizer) {
    if trackpad {
      // the motion that started the pan and the last before lifting count too.
      if recognizer.state == .began { bringPointerIntoView() }
      guard [.began, .changed, .ended].contains(recognizer.state) else { return }
      let velocity = recognizer.velocity(in: self)
      movePointer(by: recognizer.translation(in: self), speed: hypot(velocity.x, velocity.y))
      recognizer.setTranslation(.zero, in: self)
      return
    }
    guard let connection else { return }
    switch recognizer.state {
    case .began:
      guard let at = point(recognizer) else { return }
      dragging = true
      connection.mouseMove(x: at.0, y: at.1)
      connection.mouseButtonDown(.left, x: at.0, y: at.1)
    case .changed:
      guard dragging, let at = point(recognizer) else { return }
      connection.mouseMove(x: at.0, y: at.1)
    default:
      guard dragging else { return }
      dragging = false
      connection.mouseButtonUp(.left, x: macPointer.0, y: macPointer.1)
    }
  }

  // the software keyboard types into the mac while this view is first responder.
  public override var canBecomeFirstResponder: Bool { connection != nil }
  public var hasText: Bool { true }
  public var autocorrectionType: UITextAutocorrectionType { get { .no } set {} }
  public var autocapitalizationType: UITextAutocapitalizationType { get { .none } set {} }

  public func insertText(_ text: String) {
    guard let connection else { return }
    let keys = text == "\n" ? [VNCKeyCode.return] : VNCKeyCode.keyCodesFrom(characters: text)
    for key in keys {
      connection.keyDown(key)
      connection.keyUp(key)
    }
  }

  public func deleteBackward() {
    connection?.keyDown(.delete)
    connection?.keyUp(.delete)
  }

  public func toggleKeyboard() {
    if isFirstResponder { resignFirstResponder() } else { becomeFirstResponder() }
  }
}

struct ScreenShareCredential: Codable {
  let username: String
  let password: String
}

// one keychain item per host, readable only after face id or the passcode on
// this device, and never synced or backed up.
enum ScreenShareKeychain {
  private static let service = "team-machine.screen-share"

  private static func item(for host: String) -> [String: Any] {
    var query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: service,
      kSecAttrAccount as String: host,
    ]
    if let group = Bundle.main.object(forInfoDictionaryKey: "OneSecureStoreAccessGroup") as? String {
      query[kSecAttrAccessGroup as String] = group
    }
    return query
  }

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
    var attributes = item(for: host)
    attributes[kSecAttrAccessControl as String] = access
    attributes[kSecValueData as String] = try JSONEncoder().encode(credential)
    let status = SecItemAdd(attributes as CFDictionary, nil)
    guard status == errSecSuccess else {
      let message = SecCopyErrorMessageString(status, nil) as String? ?? "keychain error \(status)"
      throw NSError(domain: NSOSStatusErrorDomain, code: Int(status), userInfo: [NSLocalizedDescriptionKey: message])
    }
  }

  static func delete(host: String) {
    SecItemDelete(item(for: host) as CFDictionary)
  }
}

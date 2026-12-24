import Foundation
import Network

// finds a way to a mac's screen sharing: straight to the mac, which is fastest, or
// over the app's own connection to a fleet daemon, which dials the mac for a device
// that has no working route of its own. both start at once and direct wins when it
// answers. the rfb client only speaks tcp, so the carried stream is offered on a
// loopback port that takes one connection and closes.
final class ScreenShareTunnel: NSObject, URLSessionWebSocketDelegate {
  struct Failure: Error {
    let status: String
    let message: String
  }

  struct Endpoint {
    let host: String
    let port: UInt16
    let route: String
  }

  private static let screenSharingPort: UInt16 = 5900
  private static let connectTimeout: TimeInterval = 15
  private static let directTimeout: TimeInterval = 8
  // how long a daemon that already answered waits for the direct connection.
  private static let directGrace: TimeInterval = 1
  private let queue = DispatchQueue(label: "team-machine.screen-share-tunnel")
  private let url: URL
  private let address: String
  // the direct attempt, until it answers or fails.
  private var direct: NWConnection?
  private var directPending = false
  private var relayGreeting: Data?
  private var relayFailure: Failure?
  private var session: URLSession?
  private var socket: URLSessionWebSocketTask?
  private var listener: NWListener?
  private var local: NWConnection?
  private var completion: ((Result<Endpoint, Failure>) -> Void)?

  init(url: URL, address: String) {
    self.url = url
    self.address = address
  }

  // completes on the main queue, once the mac itself has answered.
  func open(_ completion: @escaping (Result<Endpoint, Failure>) -> Void) {
    queue.async {
      self.completion = completion
      self.openDirect()
      let configuration = URLSessionConfiguration.ephemeral
      // an unchanging screen sends nothing, which must not count as a timeout.
      configuration.timeoutIntervalForRequest = 24 * 60 * 60
      let delegateQueue = OperationQueue()
      delegateQueue.underlyingQueue = self.queue
      let session = URLSession(configuration: configuration, delegate: self, delegateQueue: delegateQueue)
      let socket = session.webSocketTask(with: self.url)
      self.session = session
      self.socket = socket
      socket.resume()
      // the mac speaks first in rfb, so the first bytes prove the whole path.
      socket.receive { result in
        self.queue.async {
          switch result {
          case .success(.data(let greeting)): self.relayAnswered(greeting)
          case .success: self.relayFailed("error", "Unexpected answer from the fleet daemon.")
          case .failure(let error): self.failFromSocket(error)
          }
        }
      }
      self.queue.asyncAfter(deadline: .now() + Self.connectTimeout) { [weak self] in
        self?.fail("unreachable", "No answer after \(Int(Self.connectTimeout)) seconds.")
      }
    }
  }

  func close() {
    queue.async { self.tearDown() }
  }

  // a mac may be known only by its short tailnet name. network.framework does not
  // apply dns search domains to a single label; getaddrinfo does.
  private static func resolve(_ name: String) -> String? {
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

  private func openDirect() {
    directPending = true
    DispatchQueue.global(qos: .userInitiated).async {
      let host = Self.resolve(self.address)
      self.queue.async {
        guard self.directPending else { return }
        guard let host else { return self.directFailed() }
        self.connectDirect(to: host)
      }
    }
    queue.asyncAfter(deadline: .now() + Self.directTimeout) { [weak self] in self?.directFailed() }
  }

  private func connectDirect(to host: String) {
    let connection = NWConnection(host: .init(host), port: .init(rawValue: Self.screenSharingPort)!, using: .tcp)
    direct = connection
    connection.stateUpdateHandler = { [weak self, weak connection] state in
      guard let self, let connection, self.direct === connection else { return }
      switch state {
      case .ready:
        // a port that opens but never speaks is not a screen.
        connection.receive(minimumIncompleteLength: 12, maximumLength: 12) { data, _, _, _ in
          guard self.direct === connection else { return }
          guard data?.count == 12 else { return self.directFailed() }
          self.finish(.success(Endpoint(host: host, port: Self.screenSharingPort, route: "direct")))
          self.tearDown()
        }
      case .failed(.posix(.ECONNREFUSED)), .waiting(.posix(.ECONNREFUSED)):
        self.fail("refused", "The Mac refused the connection.")
      case .failed, .waiting: self.directFailed()
      default: break
      }
    }
    connection.start(queue: queue)
  }

  private func directFailed() {
    guard directPending else { return }
    directPending = false
    direct?.cancel()
    direct = nil
    if let relayGreeting { listen(greeting: relayGreeting) }
    if let relayFailure { fail(relayFailure.status, relayFailure.message) }
  }

  private func relayAnswered(_ greeting: Data) {
    guard directPending else { return listen(greeting: greeting) }
    relayGreeting = greeting
    queue.asyncAfter(deadline: .now() + Self.directGrace) { [weak self] in self?.directFailed() }
  }

  private func relayFailed(_ status: String, _ message: String) {
    guard directPending else { return fail(status, message) }
    relayFailure = Failure(status: status, message: message)
  }

  private func listen(greeting: Data) {
    guard completion != nil else { return }
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
    let listener: NWListener
    do {
      listener = try NWListener(using: parameters)
    } catch {
      return fail("error", error.localizedDescription)
    }
    self.listener = listener
    listener.stateUpdateHandler = { [weak self, weak listener] state in
      guard let self, let listener else { return }
      switch state {
      case .ready:
        if let port = listener.port?.rawValue {
          self.finish(.success(Endpoint(host: "127.0.0.1", port: port, route: "through the daemon")))
        }
      case .failed(let error):
        self.fail("error", error.localizedDescription)
      default: break
      }
    }
    listener.newConnectionHandler = { [weak self] connection in
      guard let self, self.local == nil else { return connection.cancel() }
      self.local = connection
      self.listener?.cancel()
      self.listener = nil
      connection.start(queue: self.queue)
      self.deliver(greeting)
      self.sendNext()
    }
    listener.start(queue: queue)
  }

  // one message in flight each way, so a slow side holds the other back instead of
  // piling the picture up in memory.
  private func deliver(_ data: Data) {
    local?.send(content: data, completion: .contentProcessed { [weak self] error in
      guard let self else { return }
      if error != nil { return self.tearDown() }
      self.socket?.receive { result in
        self.queue.async {
          guard case .success(.data(let next)) = result else { return self.tearDown() }
          self.deliver(next)
        }
      }
    })
  }

  private func sendNext() {
    local?.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { [weak self] data, _, isComplete, error in
      guard let self else { return }
      guard let data, !data.isEmpty, error == nil else { return self.tearDown() }
      self.socket?.send(.data(data)) { error in
        self.queue.async {
          if error != nil || isComplete { return self.tearDown() }
          self.sendNext()
        }
      }
    }
  }

  // the daemon's close codes: 4001 the mac refused, 4002 the mac did not answer.
  private func failFromSocket(_ error: Error) {
    // a daemon from before this route existed answers the handshake with an error.
    if let status = (socket?.response as? HTTPURLResponse)?.statusCode, status == 403 || status == 404 {
      return relayFailed("error", "Update Team Machine on your computer, then try again.")
    }
    let reason = socket?.closeReason.flatMap { String(data: $0, encoding: .utf8) }
    switch socket?.closeCode.rawValue {
    case 4001: relayFailed("refused", reason ?? "")
    case 4002: relayFailed("unreachable", reason ?? "")
    default: relayFailed("error", error.localizedDescription)
    }
  }

  private func fail(_ status: String, _ message: String) {
    guard completion != nil else { return }
    finish(.failure(Failure(status: status, message: message)))
    tearDown()
  }

  private func finish(_ result: Result<Endpoint, Failure>) {
    guard let completion else { return }
    self.completion = nil
    DispatchQueue.main.async { completion(result) }
  }

  private func tearDown() {
    completion = nil
    directPending = false
    direct?.cancel()
    direct = nil
    relayGreeting = nil
    relayFailure = nil
    listener?.cancel()
    listener = nil
    local?.cancel()
    local = nil
    socket?.cancel(with: .goingAway, reason: nil)
    socket = nil
    session?.invalidateAndCancel()
    session = nil
  }
}

import Foundation
import Network
#if os(iOS)
import SafariServices
#endif

struct CloudProxyRequest: Codable {
  let requestId: String
  let method: String
  let target: String
  let headers: [String: String]
  let bodyBase64: String
}

@MainActor final class CloudProxy: PeachModule {
  private var server: CloudLoopbackServer?
  #if os(iOS)
  private var signIn: SignInBrowser?
  #endif

  func openSignIn(_ link: String) async throws -> String {
    #if os(iOS)
    guard signIn == nil else { throw CloudProxyError.invalidRequest }
    let browser = SignInBrowser()
    signIn = browser
    defer { signIn = nil }
    return try await browser.open(link)
    #else
    throw CloudProxyError.invalidRequest
    #endif
  }

  func cancelSignIn() {
    #if os(iOS)
    signIn?.finish("")
    #endif
  }
  private var requestHandler: ((CloudProxyRequest) -> Void)?

  init() {}

  deinit { server?.stop() }

  func onRequest(_ handler: @escaping (CloudProxyRequest) -> Void) {
    requestHandler = handler
  }

  func start() async throws -> Int {
    if server == nil {
      server = CloudLoopbackServer { [weak self] request in
        DispatchQueue.main.async { [weak self] in self?.requestHandler?(request) }
      }
    }
    guard let server else { throw CloudProxyError.notRunning }
    return Int(try await server.start())
  }

  func beginResponse(_ requestID: String, _ status: Int, _ headers: [String: String], _ bodyAllowed: Bool) async throws {
    guard let server else { throw CloudProxyError.notRunning }
    try await server.beginResponse(requestID: requestID, status: status, headers: headers, bodyAllowed: bodyAllowed)
  }

  func writeResponse(_ requestID: String, _ base64: String) async throws {
    guard let server else { throw CloudProxyError.notRunning }
    try await server.writeResponse(requestID: requestID, base64: base64)
  }

  func endResponse(_ requestID: String) async throws {
    guard let server else { throw CloudProxyError.notRunning }
    try await server.endResponse(requestID: requestID)
  }

  func failResponse(_ requestID: String, _ message: String) async throws {
    guard let server else { throw CloudProxyError.notRunning }
    try await server.failResponse(requestID: requestID, message: message)
  }

  func abortResponse(_ requestID: String) {
    server?.abortResponse(requestID: requestID)
  }
}

private enum CloudProxyError: LocalizedError {
  case invalidRequest
  case invalidResponse
  case notRunning
  case requestGone

  var errorDescription: String? {
    switch self {
    case .invalidRequest: return "Invalid loopback proxy request"
    case .invalidResponse: return "Invalid loopback proxy response"
    case .notRunning: return "Loopback proxy is not running"
    case .requestGone: return "Loopback proxy request is no longer active"
    }
  }
}

private final class CloudLoopbackServer: @unchecked Sendable {
  private static let maxHeaderBytes = 64 * 1024
  private static let maxBodyBytes = 12 * 1024 * 1024

  private let queue = DispatchQueue(label: "dev.tamagui.team-machine.cloud-proxy")
  private let onRequest: (CloudProxyRequest) -> Void
  private var listener: NWListener?
  private var readyPort: UInt16?
  private var startWaiters: [CheckedContinuation<UInt16, Error>] = []
  private var requests: [String: NWConnection] = [:]
  private var responseBodies: [String: Bool] = [:]

  init(onRequest: @escaping (CloudProxyRequest) -> Void) {
    self.onRequest = onRequest
  }

  func start(port: NWEndpoint.Port = .any) async throws -> UInt16 {
    try await withCheckedThrowingContinuation { continuation in
      queue.async {
        if let port = self.readyPort {
          continuation.resume(returning: port)
          return
        }
        self.startWaiters.append(continuation)
        guard self.listener == nil else { return }
        do {
          let parameters = NWParameters.tcp
          parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: port)
          let listener = try NWListener(using: parameters)
          self.listener = listener
          listener.newConnectionHandler = { [weak self] connection in
            self?.accept(connection)
          }
          listener.stateUpdateHandler = { [weak self] state in
            self?.listenerStateChanged(state)
          }
          listener.start(queue: self.queue)
        } catch {
          self.finishStart(.failure(error))
        }
      }
    }
  }

  func stop() {
    queue.async {
      self.listener?.cancel()
      self.listener = nil
      self.readyPort = nil
      for connection in self.requests.values {
        connection.cancel()
      }
      self.requests.removeAll()
      self.responseBodies.removeAll()
      self.finishStart(.failure(CloudProxyError.notRunning))
    }
  }

  func beginResponse(
    requestID: String,
    status: Int,
    headers: [String: String],
    bodyAllowed: Bool
  ) async throws {
    guard (200...599).contains(status) else {
      throw CloudProxyError.invalidResponse
    }
    var lines = [
      "HTTP/1.1 \(status) \(Self.reason(status))",
      "Connection: close",
      "X-Content-Type-Options: nosniff",
    ]
    if bodyAllowed {
      lines.append("Transfer-Encoding: chunked")
    }
    for (rawName, value) in headers {
      let name = rawName.lowercased()
      if name == "x-team-machine-local-cookie" {
        guard !value.contains("\r"), !value.contains("\n") else { continue }
        lines.append("set-cookie: \(value)")
        continue
      }
      guard
        ["accept-ranges", "cache-control", "content-disposition", "content-language",
         "content-range", "content-type", "etag", "last-modified", "location", "referrer-policy",
         "set-cookie", "vary"].contains(name),
        !value.contains("\r"),
        !value.contains("\n")
      else {
        continue
      }
      lines.append("\(name): \(value)")
    }
    try await send(
      requestID: requestID,
      Data((lines.joined(separator: "\r\n") + "\r\n\r\n").utf8),
      responseBodyAllowed: bodyAllowed
    )
  }

  func writeResponse(requestID: String, base64: String) async throws {
    guard let body = Data(base64Encoded: base64), !body.isEmpty else {
      if base64.isEmpty { return }
      throw CloudProxyError.invalidResponse
    }
    var chunk = Data(String(body.count, radix: 16).utf8)
    chunk.append(Data("\r\n".utf8))
    chunk.append(body)
    chunk.append(Data("\r\n".utf8))
    try await send(requestID: requestID, chunk, requiresBodyAllowed: true)
  }

  func endResponse(requestID: String) async throws {
    try await send(requestID: requestID, Data("0\r\n\r\n".utf8), final: true)
  }

  func failResponse(requestID: String, message: String) async throws {
    let safe = message.isEmpty ? "Cloud resource unavailable" : String(message.prefix(1_024))
    let body = Data(safe.utf8)
    let response = Data(
      """
      HTTP/1.1 502 Bad Gateway\r
      Connection: close\r
      Content-Type: text/plain; charset=utf-8\r
      Content-Length: \(body.count)\r
      X-Content-Type-Options: nosniff\r
      \r
      """.utf8
    ) + body
    try await send(requestID: requestID, response, final: true)
  }

  func abortResponse(requestID: String) {
    queue.async {
      self.responseBodies.removeValue(forKey: requestID)
      self.requests.removeValue(forKey: requestID)?.cancel()
    }
  }

  private func listenerStateChanged(_ state: NWListener.State) {
    switch state {
    case .ready:
      guard let port = listener?.port?.rawValue else {
        finishStart(.failure(CloudProxyError.notRunning))
        return
      }
      readyPort = port
      finishStart(.success(port))
    case let .failed(error):
      readyPort = nil
      listener = nil
      finishStart(.failure(error))
    case .cancelled:
      readyPort = nil
      listener = nil
      finishStart(.failure(CloudProxyError.notRunning))
    default:
      break
    }
  }

  private func finishStart(_ result: Result<UInt16, Error>) {
    let waiters = startWaiters
    startWaiters.removeAll()
    for waiter in waiters {
      waiter.resume(with: result)
    }
  }

  private func accept(_ connection: NWConnection) {
    connection.start(queue: queue)
    receive(connection, buffer: Data())
  }

  private func receive(_ connection: NWConnection, buffer: Data) {
    connection.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) {
      [weak self] data, _, complete, error in
      guard let self else {
        connection.cancel()
        return
      }
      if error != nil {
        connection.cancel()
        return
      }
      var next = buffer
      if let data { next.append(data) }
      do {
        if let request = try Self.parseRequest(next) {
          let requestID = UUID().uuidString
          self.requests[requestID] = connection
          self.onRequest(CloudProxyRequest(
            requestId: requestID,
            method: request.method,
            target: request.target,
            headers: request.headers,
            bodyBase64: request.body.base64EncodedString()
          ))
          return
        }
      } catch {
        self.sendImmediate(
          connection,
          status: 400,
          message: "Invalid loopback proxy request"
        )
        return
      }
      if complete || next.count > Self.maxHeaderBytes + Self.maxBodyBytes {
        self.sendImmediate(connection, status: 400, message: "Incomplete loopback proxy request")
        return
      }
      self.receive(connection, buffer: next)
    }
  }

  private func send(
    requestID: String,
    _ data: Data,
    final: Bool = false,
    responseBodyAllowed: Bool? = nil,
    requiresBodyAllowed: Bool = false
  ) async throws {
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      queue.async {
        guard let connection = self.requests[requestID] else {
          continuation.resume(throwing: CloudProxyError.requestGone)
          return
        }
        if let responseBodyAllowed {
          self.responseBodies[requestID] = responseBodyAllowed
        }
        if requiresBodyAllowed && self.responseBodies[requestID] == false {
          continuation.resume(throwing: CloudProxyError.invalidResponse)
          return
        }
        let content =
          final && self.responseBodies[requestID] == false
            ? Data()
            : data
        connection.send(
          content: content,
          contentContext: .defaultMessage,
          isComplete: final,
          completion: .contentProcessed { error in
            self.queue.async {
              if final || error != nil {
                self.responseBodies.removeValue(forKey: requestID)
                self.requests.removeValue(forKey: requestID)
                connection.cancel()
              }
              if let error {
                continuation.resume(throwing: error)
              } else {
                continuation.resume()
              }
            }
          }
        )
      }
    }
  }

  private func sendImmediate(_ connection: NWConnection, status: Int, message: String) {
    let body = Data(message.utf8)
    let response = Data(
      """
      HTTP/1.1 \(status) \(Self.reason(status))\r
      Connection: close\r
      Content-Type: text/plain; charset=utf-8\r
      Content-Length: \(body.count)\r
      \r
      """.utf8
    ) + body
    connection.send(
      content: response,
      contentContext: .finalMessage,
      isComplete: true,
      completion: .contentProcessed { _ in connection.cancel() }
    )
  }

  private static func parseRequest(_ data: Data) throws -> ParsedRequest? {
    let separator = Data("\r\n\r\n".utf8)
    guard let headerRange = data.range(of: separator) else {
      if data.count > maxHeaderBytes { throw CloudProxyError.invalidRequest }
      return nil
    }
    guard headerRange.lowerBound <= maxHeaderBytes else {
      throw CloudProxyError.invalidRequest
    }
    guard
      let headerText = String(
        data: data[..<headerRange.lowerBound],
        encoding: .utf8
      )
    else {
      throw CloudProxyError.invalidRequest
    }
    let lines = headerText.components(separatedBy: "\r\n")
    guard let first = lines.first else { throw CloudProxyError.invalidRequest }
    let requestLine = first.split(separator: " ", omittingEmptySubsequences: true)
    guard
      requestLine.count == 3,
      requestLine[2] == "HTTP/1.1" || requestLine[2] == "HTTP/1.0"
    else {
      throw CloudProxyError.invalidRequest
    }
    let method = String(requestLine[0]).uppercased()
    guard
      ["DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT"].contains(method)
    else {
      throw CloudProxyError.invalidRequest
    }
    let target = String(requestLine[1])
    guard target.hasPrefix("/"), target.count <= 16_384 else {
      throw CloudProxyError.invalidRequest
    }
    var headers: [String: String] = [:]
    for line in lines.dropFirst() {
      guard let colon = line.firstIndex(of: ":") else {
        throw CloudProxyError.invalidRequest
      }
      let name = line[..<colon].trimmingCharacters(in: .whitespaces).lowercased()
      let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
      guard
        !name.isEmpty,
        name.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }),
        !value.contains("\r"),
        !value.contains("\n")
      else {
        throw CloudProxyError.invalidRequest
      }
      headers[name] = value
    }
    let chunked = headers["transfer-encoding"]?.lowercased() == "chunked"
    if headers["transfer-encoding"] != nil && !chunked {
      throw CloudProxyError.invalidRequest
    }
    if chunked && headers["content-length"] != nil {
      throw CloudProxyError.invalidRequest
    }
    let contentLength: Int
    if let raw = headers["content-length"] {
      guard let parsed = Int(raw), parsed >= 0, parsed <= maxBodyBytes else {
        throw CloudProxyError.invalidRequest
      }
      contentLength = parsed
    } else {
      contentLength = 0
    }
    let bodyStart = headerRange.upperBound
    let body: Data
    if chunked {
      guard let decoded = try parseChunkedBody(data, start: bodyStart) else { return nil }
      body = decoded
    } else {
      guard data.count >= bodyStart + contentLength else { return nil }
      guard data.count == bodyStart + contentLength else {
        throw CloudProxyError.invalidRequest
      }
      body = data.subdata(in: bodyStart..<(bodyStart + contentLength))
    }
    return ParsedRequest(
      method: method,
      target: target,
      headers: headers,
      body: body
    )
  }

  private static func parseChunkedBody(_ data: Data, start: Int) throws -> Data? {
    var cursor = start
    var decoded = Data()
    let lineBreak = Data("\r\n".utf8)
    while true {
      guard let lineRange = data.range(of: lineBreak, in: cursor..<data.endIndex) else {
        return nil
      }
      guard
        let rawLine = String(data: data[cursor..<lineRange.lowerBound], encoding: .ascii),
        let sizeToken = rawLine.split(separator: ";", maxSplits: 1).first,
        !sizeToken.isEmpty,
        sizeToken.allSatisfy({ $0.isHexDigit }),
        let size = Int(sizeToken, radix: 16),
        size <= maxBodyBytes - decoded.count
      else {
        throw CloudProxyError.invalidRequest
      }
      cursor = lineRange.upperBound
      if size == 0 {
        guard data.count >= cursor + 2 else { return nil }
        guard data[cursor] == 13, data[cursor + 1] == 10, data.count == cursor + 2 else {
          throw CloudProxyError.invalidRequest
        }
        return decoded
      }
      guard data.count >= cursor + size + 2 else { return nil }
      decoded.append(data[cursor..<(cursor + size)])
      cursor += size
      guard data[cursor] == 13, data[cursor + 1] == 10 else {
        throw CloudProxyError.invalidRequest
      }
      cursor += 2
    }
  }

  private static func reason(_ status: Int) -> String {
    switch status {
    case 200: return "OK"
    case 201: return "Created"
    case 204: return "No Content"
    case 301: return "Moved Permanently"
    case 302: return "Found"
    case 304: return "Not Modified"
    case 400: return "Bad Request"
    case 401: return "Unauthorized"
    case 403: return "Forbidden"
    case 404: return "Not Found"
    case 409: return "Conflict"
    case 422: return "Unprocessable Content"
    case 429: return "Too Many Requests"
    case 500: return "Internal Server Error"
    case 502: return "Bad Gateway"
    case 503: return "Service Unavailable"
    default: return "Response"
    }
  }
}

private struct ParsedRequest {
  let method: String
  let target: String
  let headers: [String: String]
  let body: Data
}

#if os(iOS)
@MainActor private final class SignInBrowser: NSObject, SFSafariViewControllerDelegate {
  private var listener: CloudLoopbackServer?
  private var browser: SFSafariViewController?
  private var result: CheckedContinuation<String, Never>?
  private var cancelled = false

  func open(_ link: String) async throws -> String {
    guard let url = URL(string: link), url.scheme == "https",
          let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems,
          let state = items.first(where: { $0.name == "state" })?.value, !state.isEmpty,
          let redirect = items.first(where: { $0.name == "redirect_uri" })?.value,
          let local = URL(string: redirect), local.scheme == "http",
          local.host == "127.0.0.1" || local.host == "localhost",
          let number = local.port, number > 1023, let raw = UInt16(exactly: number),
          let port = NWEndpoint.Port(rawValue: raw) else { throw CloudProxyError.invalidRequest }
    let server = CloudLoopbackServer { [weak self] request in
      Task { @MainActor in
        guard let self, let server = self.listener else { return }
        guard request.method == "GET", request.headers["host"] == "\(local.host!):\(number)",
              let target = URLComponents(string: request.target), target.host == nil,
              target.path == local.path, let query = target.percentEncodedQuery,
              target.queryItems?.filter({ $0.name == "state" }).compactMap({ $0.value }) == [state]
        else {
          server.abortResponse(requestID: request.requestId)
          return
        }
        try? await server.beginResponse(requestID: request.requestId, status: 200,
          headers: ["Cache-Control": "no-store", "Referrer-Policy": "no-referrer"], bodyAllowed: false)
        try? await server.endResponse(requestID: request.requestId)
        self.finish(query)
      }
    }
    listener = server
    defer { server.stop() }
    _ = try await server.start(port: port)
    if cancelled { return "" }
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    guard var presenter = scenes.first(where: { $0.activationState == .foregroundActive })?.keyWindow?.rootViewController
    else { throw CloudProxyError.notRunning }
    while let presented = presenter.presentedViewController { presenter = presented }
    let view = SFSafariViewController(url: url)
    view.delegate = self
    browser = view
    return await withCheckedContinuation { continuation in
      result = continuation
      presenter.present(view, animated: true)
    }
  }

  func safariViewControllerDidFinish(_ controller: SFSafariViewController) { finish("") }

  func finish(_ query: String) {
    cancelled = true
    browser?.dismiss(animated: true)
    browser = nil
    result?.resume(returning: query)
    result = nil
  }
}
#endif

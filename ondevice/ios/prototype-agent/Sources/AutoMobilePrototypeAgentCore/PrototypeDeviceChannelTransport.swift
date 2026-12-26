import Foundation

/// The `via: "device"` channel transport: a WebSocket or a server-sent event stream from the app
/// itself, over `PrototypePinnedHttpClient`'s connections, which dial an address the egress policy
/// checked. A redirect is not followed: it is `handshake_failed` with its status, as on Android. A
/// WebSocket is pinged every 25 s; a frame over the contract's limit closes it with `too_large`.
@MainActor
final class PrototypeDeviceChannelTransport: PrototypeChannelTransport {
    typealias Dial = @Sendable (URL) async throws -> any PrototypePinnedConnection

    static let pingIntervalMs = 25000
    static let handshakeTimeoutMs = 30000

    private let dial: Dial
    private let clock: any PrototypeClock
    private let maxFrameBytes: Int
    private let transportSecurity: JSONValue?
    private let newKey: () -> String

    init(
        dial: @escaping Dial, clock: any PrototypeClock, maxFrameBytes: Int = PrototypeChannelLimits.maxFrameBytes,
        transportSecurity: JSONValue? = nil,
        newKey: @escaping () -> String = {
            Data((0 ..< 16).map { _ in UInt8.random(in: .min ... .max) }).base64EncodedString()
        }
    ) {
        self.dial = dial
        self.clock = clock
        self.maxFrameBytes = maxFrameBytes
        self.transportSecurity = transportSecurity
        self.newKey = newKey
    }

    func open(_ request: PrototypeChannelOpenRequest, listener: PrototypeChannelListener) throws
        -> any PrototypeChannelConnection
    {
        let connection = PrototypeDeviceChannelConnection(
            request: request, listener: listener, clock: clock, maxFrameBytes: maxFrameBytes,
            transportSecurity: transportSecurity, key: newKey()
        )
        connection.start(dial: dial)
        return connection
    }
}

@MainActor
private final class PrototypeDeviceChannelConnection: PrototypeChannelConnection {
    private let request: PrototypeChannelOpenRequest
    private let listener: PrototypeChannelListener
    private let clock: any PrototypeClock
    private let maxFrameBytes: Int
    private let transportSecurity: JSONValue?
    private let key: String
    private let websocket: Bool

    private var socket: (any PrototypePinnedConnection)?
    private var reader: Task<Void, Never>?
    /// The last queued write: frames leave in the order they were sent.
    private var writes: Task<Void, Never>?
    private var timer: (any PrototypeTimerHandle)?
    private var awaitingPong = false
    private var isOpen = false
    private var done = false

    init(
        request: PrototypeChannelOpenRequest, listener: PrototypeChannelListener, clock: any PrototypeClock,
        maxFrameBytes: Int, transportSecurity: JSONValue?, key: String
    ) {
        self.request = request
        self.listener = listener
        self.clock = clock
        self.maxFrameBytes = maxFrameBytes
        self.transportSecurity = transportSecurity
        self.key = key
        websocket = request.declaration["kind"] == .string("websocket")
    }

    func start(dial: @escaping PrototypeDeviceChannelTransport.Dial) {
        after(PrototypeDeviceChannelTransport.handshakeTimeoutMs) { connection in
            connection.fail(.init(code: "timeout", message: "The channel timed out."))
        }
        reader = Task { [weak self] in
            do { try await self?.run(dial) }
            catch let failure as PrototypeWebSocketDecoder.Failure {
                self?.fail(failure.error, closing: PrototypeWebSocketEncoder.close(code: failure.closeCode))
            } catch let error as PrototypeChannelError { self?.fail(error) }
            catch let error as PrototypeRequestError { self?.fail(.init(error)) }
            catch { self?.fail(.init(code: "network", message: error.localizedDescription)) }
        }
    }

    func send(_ text: String) -> Bool {
        guard isOpen, !done, websocket else { return false }
        write(PrototypeWebSocketEncoder.text(text))
        return true
    }

    func close(code: Int, reason: String) {
        guard !done else { return }
        finish(closing: isOpen && websocket ? PrototypeWebSocketEncoder.close(code: code, reason: reason) : nil)
    }

    // MARK: Reading

    private func run(_ dial: PrototypeDeviceChannelTransport.Dial) async throws {
        let (url, headers) = try target()
        let socket = try await dial(url)
        guard !done else { socket.cancel(); return }
        self.socket = socket
        let protocols = PrototypeContractValidator.strings(request.declaration["protocols"])
        try await socket.send(
            websocket
                ? PrototypeWebSocketHandshake.request(url: url, headers: headers, protocols: protocols, key: key)
                : PrototypeHTTPHead.request(url: url, headers: headers, extra: streamHeaders)
        )
        var buffer = Data()
        var head: PrototypeHTTPHead?
        while head == nil {
            try await buffer.append(read(socket))
            guard !done else { return }
            head = try PrototypeHTTPHead.take(from: &buffer)
            // An interim answer (100, 103) comes before the real one.
            if !websocket, let interim = head, (100 ..< 200).contains(interim.status) { head = nil }
        }
        guard let head else { return }
        if websocket {
            if let refusal = PrototypeWebSocketHandshake.refusal(head, key: key, protocols: protocols) { throw refusal }
            opened()
            try await readFrames(socket, first: buffer)
        } else {
            let type = head.headers["content-type"]?.lowercased().split(separator: ";").first
            guard head.status == 200 else { throw PrototypeChannelError.handshake(status: head.status) }
            guard type?.trimmingCharacters(in: .whitespaces) == "text/event-stream" else {
                throw PrototypeChannelError(
                    code: "handshake_failed", message: "The server answered \(type ?? "no type"), not text/event-stream",
                    status: head.status
                )
            }
            opened()
            try await readEvents(socket, body: PrototypeHTTPBodyStream(head: head), first: buffer)
        }
    }

    /// The URL to dial, `ws` and `wss` as `http` and `https`, and the author's headers.
    private func target() throws -> (URL, [String: String]) {
        let raw = request.declaration["url"]?.stringValue ?? ""
        let headers = (request.declaration["headers"]?.objectFields ?? [:]).compactMapValues(\.stringValue)
        if let problem = PrototypeHttpHeaderCheck.problem(in: headers) { throw problem }
        guard var parts = URLComponents(string: raw), let scheme = parts.scheme?.lowercased(), parts.host?.isEmpty == false
        else { throw PrototypeRequestError(.invalidRequest, "Not an absolute URL: \(raw)") }
        parts.scheme = ["ws": "http", "wss": "https"][scheme] ?? scheme
        guard let url = parts.url, ["http", "https"].contains(parts.scheme) else {
            throw PrototypeRequestError(.invalidRequest, "Not a channel URL: \(raw)")
        }
        guard parts.scheme == "https" ||
            PrototypeTransportSecurity.allowsCleartext(host: url.host ?? "", settings: transportSecurity)
        else { throw PrototypeRequestError(.network, PrototypeURLErrorMapping.appTransportSecurityMessage) }
        return (url, headers)
    }

    private var streamHeaders: [(String, String)] {
        [("Accept", "text/event-stream"), ("Cache-Control", "no-cache")] +
            (request.lastEventID.map { [("Last-Event-ID", $0)] } ?? [])
    }

    private func read(_ socket: any PrototypePinnedConnection) async throws -> Data {
        let bytes = try await socket.receive(maximumLength: 16 * 1024)
        guard !bytes.isEmpty || done else {
            throw PrototypeChannelError(code: "network", message: "The server closed the connection")
        }
        return bytes
    }

    private func readFrames(_ socket: any PrototypePinnedConnection, first: Data) async throws {
        var decoder = PrototypeWebSocketDecoder(maxMessageBytes: maxFrameBytes)
        decoder.append(first)
        while !done {
            while !done, let message = try decoder.next() {
                switch message {
                case let .text(text): listener.frame(text, nil, nil)
                case .binary: break
                case let .ping(payload): write(PrototypeWebSocketEncoder.pong(payload))
                case .pong: awaitingPong = false
                case let .close(code, reason):
                    finish(closing: PrototypeWebSocketEncoder.close(code: code ?? 1000))
                    // 1005 is what a close frame with no code counts as.
                    return listener.closed(code ?? 1005, reason, nil)
                }
            }
            guard !done else { return }
            try await decoder.append(read(socket))
        }
    }

    private func readEvents(
        _ socket: any PrototypePinnedConnection, body: PrototypeHTTPBodyStream, first: Data
    )
        async throws
    {
        var body = body
        var parser = PrototypeEventStreamParser(maxEventBytes: maxFrameBytes, lastEventID: request.lastEventID)
        var bytes = first
        while !done {
            for event in try parser.append(body.append(bytes)) where !done {
                listener.frame(event.data, event.event, event.id)
            }
            guard !done else { return }
            // The end of the stream is a close, not an error: the server is done.
            if !body.finished { bytes = try await socket.receive(maximumLength: 16 * 1024) }
            if body.finished || bytes.isEmpty {
                guard !done else { return }
                finish()
                return listener.closed(nil, nil, nil)
            }
        }
    }

    // MARK: State

    private func opened() {
        timer?.cancel()
        isOpen = true
        if websocket { schedulePing() }
        listener.opened()
    }

    private func schedulePing() {
        after(PrototypeDeviceChannelTransport.pingIntervalMs) { connection in
            guard !connection.awaitingPong else {
                return connection.fail(.init(code: "network", message: "The server stopped answering pings"))
            }
            connection.awaitingPong = true
            connection.write(PrototypeWebSocketEncoder.ping())
            connection.schedulePing()
        }
    }

    private func after(_ delay: Int, _ work: @escaping @MainActor (PrototypeDeviceChannelConnection) -> Void) {
        timer = clock.schedule(afterMilliseconds: delay) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, !self.done else { return }
                work(self)
            }
        }
    }

    private func write(_ frame: Data) {
        guard let socket else { return }
        let previous = writes
        // A failed write shows as a failed read, which reports it.
        writes = Task {
            await previous?.value
            try? await socket.send(frame)
        }
    }

    private func fail(_ error: PrototypeChannelError, closing frame: Data? = nil) {
        guard !done else { return }
        finish(closing: isOpen ? frame : nil)
        listener.closed(nil, nil, error)
    }

    /// Ends it once: nothing is reported after. A last frame leaves before the connection closes.
    private func finish(closing frame: Data? = nil) {
        done = true
        timer?.cancel()
        timer = nil
        if let frame { write(frame) }
        guard let socket else { reader?.cancel(); return }
        let last = writes
        Task {
            await last?.value
            socket.cancel()
        }
    }
}

/// App Transport Security binds `URLSession` only, so a channel's own connection applies the app's
/// `NSAppTransportSecurity` to a cleartext URL: a channel reaches what the app's requests may.
enum PrototypeTransportSecurity {
    /// The running app's settings.
    static var ofTheApp: JSONValue? {
        guard let settings = Bundle.main.object(forInfoDictionaryKey: "NSAppTransportSecurity"),
              let data = try? JSONSerialization.data(withJSONObject: settings) else { return nil }
        return try? JSONDecoder().decode(JSONValue.self, from: data)
    }

    static func allowsCleartext(host: String, settings: JSONValue?) -> Bool {
        let host = host.lowercased()
        if PrototypeEgressPolicy.isIPLiteral(host) { return true }
        let fields = settings?.objectFields ?? [:]
        // The longest name wins, and one of its keys may spare its subdomains.
        let domains = fields["NSExceptionDomains"]?.objectFields ?? [:]
        let named = domains.compactMap { name, value -> (Int, Bool)? in
            let name = name.lowercased(), rules = value.objectFields ?? [:]
            guard host == name || (rules["NSIncludesSubdomains"] == .bool(true) && host.hasSuffix("." + name))
            else { return nil }
            return (name.count, rules["NSExceptionAllowsInsecureHTTPLoads"] == .bool(true))
        }
        if let rule = named.max(by: { $0.0 < $1.0 }) { return rule.1 }
        if fields["NSAllowsArbitraryLoads"] == .bool(true) { return true }
        return fields["NSAllowsLocalNetworking"] == .bool(true) && (host.hasSuffix(".local") || !host.contains("."))
    }
}

extension PrototypePinnedHttpClient {
    /// A connection to a checked address of `url`'s host, for a stream rather than one exchange.
    func dial(_ url: URL) async throws -> any PrototypePinnedConnection {
        let egress = PrototypeRequestEgressCheck(policy: policy, resolver: resolver)
        return try await connect(checkedAddresses(url, egress: egress), url: url, egress: egress)
    }
}

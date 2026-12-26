@testable import AutoMobilePrototypeAgentCore
import XCTest

/// The bytes of a channel's connection, and the two transports over fakes (#4060).
@MainActor
final class PrototypeChannelTransportTests: XCTestCase {
    /// A connection whose reads the test feeds.
    private final class Socket: PrototypePinnedConnection, @unchecked Sendable {
        let remoteAddress: String? = "8.8.8.8"
        private let lock = NSLock()
        private var writes = Data()
        private var stopped = false
        private let feed: AsyncStream<Data>.Continuation
        private var chunks: AsyncStream<Data>.Iterator

        init() {
            let (stream, feed) = AsyncStream<Data>.makeStream()
            self.feed = feed
            chunks = stream.makeAsyncIterator()
        }

        var sent: Data { lock.withLock { writes } }
        var cancelled: Bool { lock.withLock { stopped } }
        func give(_ text: String) { feed.yield(Data(text.utf8)) }
        func give(_ data: Data) { feed.yield(data) }
        func end() { feed.finish() }
        func send(_ data: Data) async throws { lock.withLock { writes.append(data) } }
        func receive(maximumLength _: Int) async throws -> Data { await chunks.next() ?? Data() }
        func cancel() {
            lock.withLock { stopped = true }
            feed.finish()
        }
    }

    @MainActor
    private final class Heard {
        var log: [String] = []
        var error: PrototypeChannelError?
        var listener: PrototypeChannelListener {
            .init(
                opened: { self.log.append("opened") },
                frame: { self.log.append("frame \($0) \($1 ?? "-") \($2 ?? "-")") },
                closed: { code, reason, error in
                    self.log.append("closed \(code.map(String.init) ?? "-") \(reason ?? "-") \(error?.code ?? "-")")
                    self.error = error
                }
            )
        }
    }

    private static let key = "dGhlIHNhbXBsZSBub25jZQ=="
    private static let accepted = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
        "Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"

    private func request(_ declaration: String, lastEventID: String? = nil) throws -> PrototypeChannelOpenRequest {
        try .init(
            connectionID: "c1", prototypeID: "p", channel: "chat",
            declaration: XCTUnwrap(decodeJSON(declaration).objectFields), lastEventID: lastEventID
        )
    }

    private func eventually(_ what: String, line: UInt = #line, _ condition: () -> Bool) async throws {
        for _ in 0 ..< 2000 {
            if condition() { return }
            try await Task.sleep(for: .milliseconds(1))
        }
        XCTFail("never: \(what)", line: line)
    }

    private func open(
        _ declaration: String, lastEventID: String? = nil, clock: ManualClock = .init()
    ) throws
        -> (Socket, Heard, any PrototypeChannelConnection)
    {
        let socket = Socket(), heard = Heard()
        let transport = PrototypeDeviceChannelTransport(
            dial: { _ in socket }, clock: clock, maxFrameBytes: 32,
            transportSecurity: .object(["NSAllowsArbitraryLoads": .bool(true)]), newKey: { Self.key }
        )
        let connection = try transport.open(request(declaration, lastEventID: lastEventID), listener: heard.listener)
        return (socket, heard, connection)
    }

    /// A server's frame: unmasked.
    private func frame(_ first: UInt8, _ payload: String) -> Data {
        Data([first, UInt8(payload.utf8.count)]) + Data(payload.utf8)
    }

    // MARK: Bytes

    func testTheWebSocketAcceptKeyIsTheProtocolsOwnExample() {
        XCTAssertEqual(PrototypeWebSocketHandshake.accept(for: Self.key), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
    }

    func testMessagesAreReadAByteAtATimeAndInFragments() throws {
        var decoder = PrototypeWebSocketDecoder(maxMessageBytes: 32)
        var read: [PrototypeWebSocketDecoder.Message] = []
        let frames: [Data] = [
            frame(0x81, "hi"), frame(0x01, "a"), frame(0x89, "p"), frame(0x00, "b"), frame(0x80, "c"), frame(0x82, "bin"),
            Data([0x88, 5, 0x03, 0xE9]), Data("bye".utf8),
        ]
        let bytes = Data(frames.joined())
        for byte in bytes {
            decoder.append(Data([byte]))
            while let message = try decoder.next() {
                read.append(message)
            }
        }
        XCTAssertEqual(read, [.text("hi"), .ping(Data("p".utf8)), .text("abc"), .binary, .close(code: 1001, reason: "bye")])
    }

    func testBadFramesEndTheConnection() {
        let cases: [([UInt8], Int)] = [
            ([0x81, 0x82, 0, 0, 0, 0, 1, 1], 1002), ([0xC1, 0], 1002), ([0x80, 0], 1002),
            ([0x09, 0], 1002), ([0x83, 0], 1002), ([0x88, 1, 0], 1002),
            ([0x81, 1, 0xFF], 1007), ([0x81, 33], 1009),
            ([0x81, 127, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 1009),
        ]
        for (bytes, code) in cases {
            var decoder = PrototypeWebSocketDecoder(maxMessageBytes: 32)
            decoder.append(Data(bytes))
            XCTAssertThrowsError(try decoder.next(), "\(bytes)") {
                XCTAssertEqual(($0 as? PrototypeWebSocketDecoder.Failure)?.closeCode, code, "\(bytes)")
            }
        }
    }

    func testAClientsFramesAreMaskedAndMeasured() {
        let mask: [UInt8] = [1, 2, 3, 4]
        // "abcde", each byte xored with the mask's.
        let masked: [UInt8] = [0x81, 0x85, 1, 2, 3, 4, 0x60, 0x60, 0x60, 0x60, 0x64]
        XCTAssertEqual(Array(PrototypeWebSocketEncoder.frame(0x1, Data("abcde".utf8), mask: mask)), masked)
        XCTAssertEqual(Array(PrototypeWebSocketEncoder.frame(0x1, Data(count: 300), mask: mask).prefix(4)), [0x81, 0xFE, 1, 44])
        XCTAssertEqual(
            Array(PrototypeWebSocketEncoder.frame(0x1, Data(count: 65536), mask: mask).prefix(10)),
            [0x81, 0xFF, 0, 0, 0, 0, 0, 1, 0, 0]
        )
        let reason = String(repeating: "é", count: 80)
        XCTAssertEqual(PrototypeWebSocketEncoder.close(code: 1000, reason: reason).count, 6 + 2 + 122, "whole characters")
    }

    func testAStreamsBodyIsReadInAnyFraming() throws {
        func read(_ header: String, _ body: [String]) throws -> (String, Bool) {
            var buffer = Data("HTTP/1.1 200 OK\r\n\(header)\r\n\r\n".utf8)
            let head = try XCTUnwrap(PrototypeHTTPHead.take(from: &buffer))
            XCTAssertTrue(buffer.isEmpty)
            var stream = try PrototypeHTTPBodyStream(head: head)
            let text = try body.map { try String(decoding: stream.append(Data($0.utf8)), as: UTF8.self) }.joined()
            return (text, stream.finished)
        }
        let chunked = try read("Transfer-Encoding: chunked", ["3\r", "\nab", "c\r\n2;x=1\r\nde\r\n0\r\n\r\n"])
        XCTAssertEqual(chunked.0, "abcde")
        XCTAssertTrue(chunked.1)
        let sized = try read("Content-Length: 4", ["ab", "cdef"])
        XCTAssertEqual(sized.0, "abcd")
        XCTAssertTrue(sized.1)
        let open = try read("X: y", ["ab", "cd"])
        XCTAssertEqual(open.0, "abcd")
        XCTAssertFalse(open.1)
        XCTAssertThrowsError(try read("Transfer-Encoding: chunked", ["zz\r\n"]))
    }

    func testEventsAreReadAsTheStandardSays() throws {
        var parser = PrototypeEventStreamParser(maxEventBytes: 32, lastEventID: "0")
        let text = "\u{FEFF}: comment\ndata: a\r\ndata:b\r\rid: 7\nevent: tick\ndata\n\nevent: none\n\ndata:  c\nretry: 5\n\n"
        var events: [PrototypeEventStreamParser.Event] = []
        for byte in text.utf8 {
            events += try parser.append(Data([byte]))
        }
        XCTAssertEqual(events, [
            .init(data: "a\nb", event: nil, id: "0"), .init(data: "", event: "tick", id: "7"),
            .init(data: " c", event: nil, id: "7"),
        ])
        XCTAssertThrowsError(try parser.append(Data(("data:" + String(repeating: "x", count: 33) + "\n\n").utf8)))
        XCTAssertThrowsError(try parser.append(Data(String(repeating: "x", count: 64).utf8)), "a line without an end")
    }

    // MARK: From the app itself

    func testAWebSocketOpensTalksAndCloses() async throws {
        let (socket, heard, connection) = try open(
            #"{"kind":"websocket","url":"wss://e.com/chat?room=1","protocols":["v1"],"headers":{"X-A":"b"}}"#
        )
        XCTAssertFalse(connection.send("early"))
        try await eventually("asked") { !socket.sent.isEmpty }
        let asked = String(decoding: socket.sent, as: UTF8.self)
        XCTAssertTrue(asked.hasPrefix("GET /chat?room=1 HTTP/1.1\r\nHost: e.com\r\nUpgrade: websocket\r\n"), asked)
        XCTAssertTrue(asked.hasSuffix("Sec-WebSocket-Protocol: v1\r\nX-A: b\r\n\r\n"), asked)
        // The first frame may come with the answer.
        socket.give(Data((Self.accepted + "Sec-WebSocket-Protocol: v1\r\n\r\n").utf8) + frame(0x81, "hi"))
        try await eventually("a frame") { heard.log.count == 2 }
        let before = socket.sent.count
        XCTAssertTrue(connection.send("yo"))
        socket.give(frame(0x89, ""))
        try await eventually("a send and a pong") { socket.sent.count == before + 8 + 6 }
        XCTAssertEqual(socket.sent[before], 0x81)
        XCTAssertEqual(socket.sent[before + 8], 0x8A)
        socket.give(Data([0x88, 4, 0x0F, 0xA1]) + Data("no".utf8))
        try await eventually("closed") { heard.log.count == 3 && socket.cancelled }
        XCTAssertEqual(heard.log, ["opened", "frame hi - -", "closed 4001 no -"])
        XCTAssertFalse(connection.send("late"))
    }

    func testARefusedHandshakeSaysItsStatus() async throws {
        for (declaration, answer, status) in [
            (#"{"kind":"websocket","url":"ws://e.com"}"#, "HTTP/1.1 302 Found\r\nLocation: http://x\r\n\r\n", 302),
            (#"{"kind":"sse","url":"http://e.com"}"#, "HTTP/1.1 503 Busy\r\n\r\n", 503),
            (#"{"kind":"sse","url":"http://e.com"}"#, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n", 200),
            (#"{"kind":"websocket","url":"ws://e.com"}"#, "HTTP/1.1 101 Ok\r\nUpgrade: websocket\r\n\r\n", 101),
        ] {
            let (socket, heard, connection) = try open(declaration)
            socket.give(answer)
            try await eventually("closed") { socket.cancelled }
            XCTAssertEqual(heard.log, ["closed - - handshake_failed"], answer)
            XCTAssertEqual(heard.error?.status, status)
            // Held until here: a connection nobody holds ends, as when its prototype goes.
            connection.close(code: 1000, reason: "")
        }
    }

    func testAnEventStreamAsksForWhatItMissedAndEndsWithTheServer() async throws {
        let (socket, heard, connection) = try open(#"{"kind":"sse","url":"http://e.com:81/s"}"#, lastEventID: "6")
        try await eventually("asked") { !socket.sent.isEmpty }
        let asked = String(decoding: socket.sent, as: UTF8.self)
        XCTAssertTrue(asked.contains("Host: e.com:81\r\nAccept: text/event-stream\r\n"), asked)
        XCTAssertTrue(asked.contains("Last-Event-ID: 6\r\n"), asked)
        socket.give("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\r\ndata: a\n\nid: 8\n")
        socket.give("event: e\ndata: b\n\n")
        socket.end()
        try await eventually("closed") { socket.cancelled }
        XCTAssertEqual(heard.log, ["opened", "frame a - 6", "frame b e 8", "closed - - -"])
        XCTAssertFalse(connection.send("no"))
    }

    func testAFrameOverTheLimitClosesTheChannel() async throws {
        let (socket, heard, connection) = try open(#"{"kind":"websocket","url":"ws://e.com"}"#)
        socket.give(Data((Self.accepted + "\r\n").utf8) + Data([0x81, 33]))
        try await eventually("closed") { socket.cancelled }
        XCTAssertEqual(heard.log, ["opened", "closed - - too_large"])
        XCTAssertEqual(socket.sent.suffix(8).first, 0x88, "with a close frame")
        XCTAssertFalse(connection.send("late"))
    }

    func testAClosedConnectionSaysNothingMore() async throws {
        let (socket, heard, connection) = try open(#"{"kind":"websocket","url":"ws://e.com"}"#)
        socket.give(Data((Self.accepted + "\r\n").utf8))
        try await eventually("opened") { heard.log.count == 1 }
        connection.close(code: 1000, reason: "")
        connection.close(code: 1000, reason: "")
        try await eventually("cancelled") { socket.cancelled }
        XCTAssertEqual(socket.sent.suffix(8).first, 0x88)
        try await Task.sleep(for: .milliseconds(20))
        XCTAssertEqual(heard.log, ["opened"])
    }

    func testAnAddressTheAppMayNotReachIsBlocked() async throws {
        let heard = Heard()
        let transport = PrototypeDeviceChannelTransport(dial: PrototypePinnedHttpClient().dial, clock: ManualClock())
        let connection = try transport.open(request(#"{"kind":"websocket","url":"wss://169.254.169.254/"}"#), listener: heard.listener)
        try await eventually("closed") { !heard.log.isEmpty }
        XCTAssertEqual(heard.log, ["closed - - blocked_destination"])
        XCTAssertFalse(connection.send("late"))
    }

    func testACleartextChannelNeedsTheAppsLeave() async throws {
        let heard = Heard()
        let transport = PrototypeDeviceChannelTransport(dial: { _ in throw URLError(.badURL) }, clock: ManualClock())
        let connection = try transport.open(request(#"{"kind":"websocket","url":"ws://e.com/"}"#), listener: heard.listener)
        try await eventually("closed") { !heard.log.isEmpty }
        XCTAssertEqual(heard.error?.message, PrototypeURLErrorMapping.appTransportSecurityMessage)
        XCTAssertFalse(connection.send("late"))

        let settings = try decodeJSON("""
        {"NSAllowsArbitraryLoads":true,"NSExceptionDomains":{
          "e.com":{"NSIncludesSubdomains":true,"NSExceptionAllowsInsecureHTTPLoads":false},
          "dev.e.com":{"NSExceptionAllowsInsecureHTTPLoads":true}}}
        """)
        for (host, allowed) in [("x.com", true), ("a.e.com", false), ("dev.e.com", true), ("a.dev.e.com", false)] {
            XCTAssertEqual(PrototypeTransportSecurity.allowsCleartext(host: host, settings: settings), allowed, host)
        }
        let local = try decodeJSON(#"{"NSAllowsLocalNetworking":true}"#)
        for (host, allowed) in [("mac.local", true), ("mac", true), ("e.com", false), ("192.168.1.2", true)] {
            XCTAssertEqual(PrototypeTransportSecurity.allowsCleartext(host: host, settings: local), allowed, host)
        }
        XCTAssertFalse(PrototypeTransportSecurity.allowsCleartext(host: "mac.local", settings: nil))
    }

    // MARK: Through the host

    func testTheHostRelaysAChannel() throws {
        let transport = PrototypeHostChannelTransport(), heard = Heard()
        var sent: [[String: Any]] = [], forgotten: [String] = []
        transport.link = .init(
            open: { frame, _ in sent.append(frame); return true }, send: { frame, _ in sent.append(frame) },
            forget: { forgotten.append($0) }
        )
        let connection = try transport.open(
            request(#"{"kind":"sse","url":"https://e.com","headers":{"X-A":"b"}}"#, lastEventID: "6"),
            listener: heard.listener
        )
        XCTAssertEqual(sent[0] as NSDictionary, [
            "type": "prototype_channel_open", "connectionId": "c1", "prototypeId": "p", "channel": "chat",
            "kind": "sse", "url": "https://e.com", "headers": ["X-A": "b"], "lastEventId": "6",
        ] as NSDictionary)
        func receive(_ type: String, _ fields: [String: Any] = [:]) -> Bool {
            transport.receive(["type": type, "connectionId": "c1"].merging(fields) { $1 })
        }
        XCTAssertFalse(receive("prototype_response"))
        XCTAssertTrue(receive("prototype_channel_opened"))
        XCTAssertTrue(receive("prototype_channel_frame", ["data": "x", "event": "e", "id": "7"]))
        XCTAssertTrue(connection.send("yo"))
        XCTAssertEqual(sent[1]["data"] as? String, "yo")
        XCTAssertTrue(receive("prototype_channel_closed", ["error": ["code": "handshake_failed", "message": "m", "status": 503]]))
        XCTAssertEqual(heard.log, ["opened", "frame x e 7", "closed - - handshake_failed"])
        XCTAssertEqual(heard.error?.status, 503)
        XCTAssertEqual(forgotten, ["c1"])
        XCTAssertTrue(receive("prototype_channel_frame", ["data": "late"]), "still a channel's frame")
        XCTAssertFalse(connection.send("late"))
        XCTAssertEqual(heard.log.count, 3)
    }

    func testALostOrMissingHostFailsTheChannel() throws {
        let transport = PrototypeHostChannelTransport(), alone = Heard(), left = Heard()
        let spec = try request(#"{"kind":"websocket","url":"wss://e.com"}"#)
        _ = try transport.open(spec, listener: alone.listener)
        XCTAssertEqual(alone.log, ["closed - - network"])
        XCTAssertEqual(alone.error?.message, PrototypeHostChannelTransport.noHost)
        transport.link = .init(open: { _, _ in true }, send: { _, _ in }, forget: { _ in })
        _ = try transport.open(spec, listener: left.listener)
        transport.hostLost(["a request", "c1"])
        XCTAssertEqual(left.log, ["closed - - network"])
        XCTAssertEqual(left.error?.message, PrototypeHostChannelTransport.hostLost)
    }
}

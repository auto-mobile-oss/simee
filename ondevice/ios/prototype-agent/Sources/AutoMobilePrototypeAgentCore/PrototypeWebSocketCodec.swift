import CryptoKit
import Foundation

/// The client side of a WebSocket (RFC 6455) over bytes the caller moves. Network.framework's own
/// WebSocket dials a URL, so it can't be held to an address the egress policy checked, and reports
/// neither the status of a refused handshake nor the subprotocol the server picked.
enum PrototypeWebSocketHandshake {
    static func request(url: URL, headers: [String: String], protocols: [String], key: String) -> Data {
        var extra = [
            ("Upgrade", "websocket"), ("Connection", "Upgrade"), ("Sec-WebSocket-Key", key),
            ("Sec-WebSocket-Version", "13"),
        ]
        if !protocols.isEmpty { extra.append(("Sec-WebSocket-Protocol", protocols.joined(separator: ", "))) }
        return PrototypeHTTPHead.request(url: url, headers: headers, extra: extra)
    }

    static func accept(for key: String) -> String {
        let digest = Insecure.SHA1.hash(data: Data((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").utf8))
        return Data(digest).base64EncodedString()
    }

    /// Why `head` doesn't open the WebSocket asked for with `key`; nil when it does.
    static func refusal(_ head: PrototypeHTTPHead, key: String, protocols: [String]) -> PrototypeChannelError? {
        guard head.status == 101 else { return .handshake(status: head.status) }
        let upgrades = head.headers["connection"]?.lowercased().split(separator: ",")
            .contains { $0.trimmingCharacters(in: .whitespaces) == "upgrade" } == true
        guard upgrades, head.headers["upgrade"]?.lowercased() == "websocket",
              head.headers["sec-websocket-accept"] == accept(for: key),
              head.headers["sec-websocket-extensions"] == nil,
              head.headers["sec-websocket-protocol"].map(protocols.contains) ?? true
        else {
            return .init(
                code: "handshake_failed", message: "The server's WebSocket handshake answer is not valid", status: 101
            )
        }
        return nil
    }
}

struct PrototypeWebSocketDecoder {
    enum Message: Equatable {
        case text(String)
        /// Channels carry text; a binary message is skipped, as on Android.
        case binary
        case ping(Data)
        case pong
        case close(code: Int?, reason: String)
    }

    /// What ends the connection, with the close code to send.
    struct Failure: Error, Equatable {
        let closeCode: Int
        let error: PrototypeChannelError
    }

    private let maxMessageBytes: Int
    private var buffer = Data()
    /// The first frame's opcode and the bytes so far of a message in fragments.
    private var partial: (opcode: UInt8, data: Data)?

    init(maxMessageBytes: Int) { self.maxMessageBytes = maxMessageBytes }

    mutating func append(_ bytes: Data) { buffer.append(bytes) }

    /// The next whole message, or nil until one is there.
    mutating func next() throws -> Message? {
        while let frame = try takeFrame() {
            switch frame.opcode {
            case 0x8: return try Self.close(frame.payload)
            case 0x9: return .ping(frame.payload)
            case 0xA: return .pong
            case 0x0:
                guard var joined = partial else { throw Self.violation("a continuation of no message") }
                joined.data.append(frame.payload)
                guard frame.final else { partial = joined; continue }
                partial = nil
                return try Self.message(joined.opcode, joined.data)
            case 0x1, 0x2:
                guard partial == nil else { throw Self.violation("a new message inside a fragmented one") }
                guard frame.final else { partial = (frame.opcode, frame.payload); continue }
                return try Self.message(frame.opcode, frame.payload)
            default: throw Self.violation("unknown opcode \(frame.opcode)")
            }
        }
        return nil
    }

    private mutating func takeFrame() throws -> (final: Bool, opcode: UInt8, payload: Data)? {
        let start = buffer.startIndex
        guard buffer.count >= 2 else { return nil }
        let first = buffer[start], second = buffer[start + 1]
        let opcode = first & 0x0F
        let final = first & 0x80 != 0
        guard first & 0x70 == 0 else { throw Self.violation("reserved bits are set") }
        guard second & 0x80 == 0 else { throw Self.violation("a server's frame is masked") }
        var length = UInt64(second & 0x7F)
        if opcode & 0x8 != 0, !final || length > 125 { throw Self.violation("a control frame is too long or fragmented") }
        var header = 2
        if length >= 126 {
            let extra = length == 126 ? 2 : 8
            guard buffer.count >= header + extra else { return nil }
            length = buffer[(start + 2) ..< (start + 2 + extra)].reduce(0) { $0 << 8 | UInt64($1) }
            header += extra
        }
        // Checked before the payload is waited for, so a huge length holds no memory.
        guard length <= UInt64(maxMessageBytes), Int(length) + (partial?.data.count ?? 0) <= maxMessageBytes else {
            throw Failure(closeCode: 1009, error: .init(PrototypeEventStreamParser.tooLarge(maxMessageBytes)))
        }
        let end = header + Int(length)
        guard buffer.count >= end else { return nil }
        let payload = Data(buffer[(start + header) ..< (start + end)])
        buffer = Data(buffer[(start + end)...])
        return (final, opcode, payload)
    }

    private static func message(_ opcode: UInt8, _ data: Data) throws -> Message {
        guard opcode == 0x1 else { return .binary }
        guard let text = String(data: data, encoding: .utf8) else {
            throw Failure(closeCode: 1007, error: .init(code: "network", message: "The server sent text that is not UTF-8"))
        }
        return .text(text)
    }

    private static func close(_ payload: Data) throws -> Message {
        guard !payload.isEmpty else { return .close(code: nil, reason: "") }
        guard payload.count >= 2, let reason = String(data: payload.dropFirst(2), encoding: .utf8)
        else { throw violation("a malformed close") }
        return .close(code: Int(payload[payload.startIndex]) << 8 | Int(payload[payload.startIndex + 1]), reason: reason)
    }

    private static func violation(_ what: String) -> Failure {
        .init(closeCode: 1002, error: .init(code: "network", message: "WebSocket protocol error: \(what)"))
    }
}

/// A client's frames: whole, and masked as the protocol asks of a client.
enum PrototypeWebSocketEncoder {
    static func text(_ text: String) -> Data { frame(0x1, Data(text.utf8)) }
    static func ping() -> Data { frame(0x9, Data()) }
    static func pong(_ payload: Data) -> Data { frame(0xA, payload) }

    static func close(code: Int, reason: String = "") -> Data {
        var payload = Data([UInt8(truncatingIfNeeded: code >> 8), UInt8(truncatingIfNeeded: code)])
        // A control frame holds 125 bytes; whole characters only.
        for character in reason {
            let bytes = Data(String(character).utf8)
            guard payload.count + bytes.count <= 125 else { break }
            payload.append(bytes)
        }
        return frame(0x8, payload)
    }

    static func frame(
        _ opcode: UInt8, _ payload: Data, mask: [UInt8] = (0 ..< 4).map { _ in UInt8.random(in: .min ... .max) }
    )
        -> Data
    {
        var out = Data([0x80 | opcode])
        switch payload.count {
        case ..<126: out.append(0x80 | UInt8(payload.count))
        case ..<65536:
            out.append(0x80 | 126)
            out.append(contentsOf: [UInt8(payload.count >> 8), UInt8(payload.count & 0xFF)])
        default:
            out.append(0x80 | 127)
            out.append(contentsOf: (0 ..< 8).reversed().map { UInt8(truncatingIfNeeded: payload.count >> ($0 * 8)) })
        }
        out.append(contentsOf: mask)
        out.append(contentsOf: payload.enumerated().map { $1 ^ mask[$0 % 4] })
        return out
    }
}

extension PrototypeChannelError {
    /// A request's failure as a channel's: the codes are the same words.
    init(_ error: PrototypeRequestError) {
        self.init(code: error.code.rawValue, message: error.message)
    }

    static func handshake(status: Int) -> PrototypeChannelError {
        .init(
            code: "handshake_failed", message: "The server answered \(status) instead of opening the channel",
            status: status
        )
    }
}

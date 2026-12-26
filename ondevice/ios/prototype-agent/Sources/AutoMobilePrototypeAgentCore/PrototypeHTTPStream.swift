import Foundation

/// The head of an HTTP/1.1 response whose body is a stream (a server-sent event channel) or not HTTP
/// at all (a WebSocket). `PrototypeHTTP1Codec` reads a whole body; this one stops after the head.
struct PrototypeHTTPHead: Equatable {
    static let maxBytes = 64 * 1024

    let status: Int
    /// Names lower-cased; a repeated field's values joined with `, `.
    let headers: [String: String]

    /// The head at the start of `buffer`, removed from it, or nil until all of it is there.
    static func take(from buffer: inout Data) throws -> PrototypeHTTPHead? {
        guard let end = buffer.range(of: Data("\r\n\r\n".utf8)) else {
            guard buffer.count <= maxBytes else { throw malformed }
            return nil
        }
        guard end.upperBound - buffer.startIndex <= maxBytes else { throw malformed }
        let lines = String(decoding: buffer[..<end.lowerBound], as: UTF8.self).components(separatedBy: "\r\n")
        buffer = Data(buffer[end.upperBound...])
        let start = (lines.first ?? "").split(separator: " ", maxSplits: 2)
        guard start.count >= 2, start[0].hasPrefix("HTTP/1."), start[1].count == 3, let status = Int(start[1])
        else { throw malformed }
        var headers: [String: String] = [:]
        for line in lines.dropFirst() {
            guard let colon = line.firstIndex(of: ":"), colon != line.startIndex else { throw malformed }
            let name = line[..<colon].lowercased()
            let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            headers[name] = headers[name].map { "\($0), \(value)" } ?? value
        }
        return .init(status: status, headers: headers)
    }

    /// A GET for `url` with the author's headers; `extra` wins over one of the same name.
    static func request(url: URL, headers: [String: String], extra: [(String, String)]) -> Data {
        let parts = URLComponents(url: url, resolvingAgainstBaseURL: true)
        let path = parts.map { $0.percentEncodedPath.isEmpty ? "/" : $0.percentEncodedPath } ?? "/"
        let query = parts?.percentEncodedQuery.map { "?\($0)" } ?? ""
        let name = parts?.percentEncodedHost ?? url.host ?? ""
        let standard = url.scheme?.lowercased() == "https" ? 443 : 80
        let host = url.port.map { $0 == standard ? name : "\(name):\($0)" } ?? name
        let taken = Set(extra.map { $0.0.lowercased() } + ["host"])
        let authored = headers.filter { !taken.contains($0.key.lowercased()) }.sorted { $0.key < $1.key }
        let lines = ["GET \(path)\(query) HTTP/1.1", "Host: \(host)"] +
            extra.map { "\($0.0): \($0.1)" } + authored.map { "\($0.key): \($0.value)" }
        return Data((lines.joined(separator: "\r\n") + "\r\n\r\n").utf8)
    }

    static let malformed = PrototypeRequestError(.invalidResponse, "Malformed HTTP/1.1 response.")
}

/// A streamed response body as it arrives: chunked, of a declared length, or up to the end of the
/// connection.
struct PrototypeHTTPBodyStream {
    private enum Framing {
        case size
        case chunk(Int)
        case chunkEnd
        case length(Int)
        case untilClose
        case done
    }

    private var framing: Framing
    private var buffer = Data()

    var finished: Bool {
        if case .done = framing { return true }
        return false
    }

    init(head: PrototypeHTTPHead) throws {
        if let coding = head.headers["transfer-encoding"] {
            guard coding.lowercased() == "chunked" else { throw PrototypeHTTPHead.malformed }
            framing = .size
        } else if let text = head.headers["content-length"] {
            guard let length = Int(text), length >= 0 else { throw PrototypeHTTPHead.malformed }
            framing = length == 0 ? .done : .length(length)
        } else { framing = .untilClose }
    }

    /// What `bytes` adds to the body.
    mutating func append(_ bytes: Data) throws -> Data {
        buffer.append(bytes)
        var body = Data()
        while true {
            switch framing {
            case .untilClose:
                body.append(take(buffer.count))
                return body
            case let .length(left):
                let part = take(min(left, buffer.count))
                body.append(part)
                framing = part.count == left ? .done : .length(left - part.count)
                return body
            case .size:
                guard let line = try takeLine() else { return body }
                let digits = line.prefix { $0 != ";" }.trimmingCharacters(in: .whitespaces)
                guard !digits.isEmpty, digits.count <= 8, digits.allSatisfy(\.isHexDigit), let size = Int(digits, radix: 16)
                else { throw PrototypeHTTPHead.malformed }
                // Trailers carry nothing a stream uses, and the connection ends with the body.
                framing = size == 0 ? .done : .chunk(size)
            case let .chunk(left):
                guard !buffer.isEmpty else { return body }
                let part = take(min(left, buffer.count))
                body.append(part)
                framing = part.count == left ? .chunkEnd : .chunk(left - part.count)
            case .chunkEnd:
                guard let line = try takeLine() else { return body }
                guard line.isEmpty else { throw PrototypeHTTPHead.malformed }
                framing = .size
            case .done:
                return body
            }
        }
    }

    private mutating func take(_ count: Int) -> Data {
        let part = Data(buffer.prefix(count))
        buffer = Data(buffer.dropFirst(count))
        return part
    }

    private mutating func takeLine() throws -> String? {
        guard let end = buffer.range(of: Data("\r\n".utf8)) else {
            guard buffer.count <= 1024 else { throw PrototypeHTTPHead.malformed }
            return nil
        }
        let line = String(decoding: buffer[..<end.lowerBound], as: UTF8.self)
        buffer = Data(buffer[end.upperBound...])
        return line
    }
}

/// Server-sent events out of a `text/event-stream` body, as the HTML standard reads it.
struct PrototypeEventStreamParser {
    struct Event: Equatable {
        let data: String
        let event: String?
        /// The last id the stream gave, which holds until another one.
        let id: String?
    }

    private let maxEventBytes: Int
    private var line = Data()
    private var afterCarriageReturn = false
    private var atStart = true
    private var data = ""
    private var hasData = false
    private var name: String?
    private var id: String?

    init(maxEventBytes: Int, lastEventID: String? = nil) {
        self.maxEventBytes = maxEventBytes
        id = lastEventID
    }

    /// The events `bytes` completes. Throws `too_large` once an event passes the limit.
    mutating func append(_ bytes: Data) throws -> [Event] {
        var events: [Event] = []
        for byte in bytes {
            defer { afterCarriageReturn = byte == 0x0D }
            switch byte {
            // CR, LF and CR LF each end one line.
            case 0x0A where afterCarriageReturn: continue
            case 0x0A, 0x0D:
                if let event = finishLine() { events.append(event) }
            default: line.append(byte)
            }
            guard line.count + data.utf8.count <= maxEventBytes + Self.fieldRoom else {
                throw Self.tooLarge(maxEventBytes)
            }
        }
        for event in events where event.data.utf8.count > maxEventBytes {
            throw Self.tooLarge(maxEventBytes)
        }
        return events
    }

    /// Room for a field's name beside the data it carries.
    private static let fieldRoom = 16

    static func tooLarge(_ limit: Int) -> PrototypeRequestError {
        .init(.tooLarge, "A frame is limited to \(limit) bytes")
    }

    private mutating func finishLine() -> Event? {
        var text = String(decoding: line, as: UTF8.self)
        line = Data()
        if atStart {
            atStart = false
            if text.first == "\u{FEFF}" { text.removeFirst() }
        }
        guard !text.isEmpty else {
            defer { data = ""; hasData = false; name = nil }
            return hasData ? Event(data: data, event: name, id: id) : nil
        }
        let colon = text.firstIndex(of: ":")
        let field = colon.map { String(text[..<$0]) } ?? text
        var value = colon.map { text[text.index(after: $0)...] } ?? ""
        if value.first == " " { value = value.dropFirst() }
        switch field {
        case "data":
            data += hasData ? "\n\(value)" : String(value)
            hasData = true
        case "event": name = value.isEmpty ? nil : String(value)
        case "id" where !value.contains("\0"): id = String(value)
        // `retry` is the spec's own reconnect setting here; a comment has an empty field name.
        default: break
        }
        return nil
    }
}

import Foundation

/// The `via: "host"` channel transport, as `HostPrototypeChannelTransport` on Android: the host holds
/// the WebSocket or event stream and relays it over the agent's socket (`prototype_channel_open`,
/// `_send` and `_close` out; `_opened`, `_frame` and `_closed` back). Every frame of a connection goes
/// to the host its open went to; when that host goes away the connection fails with `network` and
/// the controller's backoff decides what happens next.
@MainActor
final class PrototypeHostChannelTransport: PrototypeChannelTransport {
    /// Where the frames go: `open` picks the latest host for a connection id and is false when there is
    /// none, `send` goes to the host that has it, `forget` ends the id.
    struct Link {
        let open: (_ frame: [String: Any], _ id: String) -> Bool
        let send: (_ frame: [String: Any], _ id: String) -> Void
        let forget: (_ id: String) -> Void
    }

    static let framePrefix = "prototype_channel_"
    static let noHost = "No host is connected to relay this channel (via \"host\"). " +
        "Connect one, or set via \"device\" to connect from the app itself."
    static let hostLost = "The host disconnected while the channel was open."

    var link: Link?
    private var listeners: [String: PrototypeChannelListener] = [:]

    func open(_ request: PrototypeChannelOpenRequest, listener: PrototypeChannelListener) throws
        -> any PrototypeChannelConnection
    {
        let id = request.connectionID
        listeners[id] = listener
        if link?.open(Self.openFrame(request), id) != true {
            listeners[id] = nil
            listener.closed(nil, nil, .init(code: "network", message: Self.noHost))
        }
        return Connection(transport: self, id: id)
    }

    /// Whether `message` was a host's channel frame, which is then delivered.
    func receive(_ message: [String: Any]) -> Bool {
        guard let type = message["type"] as? String, type.hasPrefix(Self.framePrefix) else { return false }
        guard let id = message["connectionId"] as? String, let listener = listeners[id] else { return true }
        switch type.dropFirst(Self.framePrefix.count) {
        case "opened": listener.opened()
        case "frame":
            if let data = message["data"] as? String {
                listener.frame(data, message["event"] as? String, message["id"] as? String)
            }
        case "closed":
            end(id)
            listener.closed(message["code"] as? Int, message["reason"] as? String, Self.error(message["error"]))
        default: break
        }
        return true
    }

    /// The host of these connections went away; ids that are no channel's are left to others.
    func hostLost(_ ids: [String]) {
        for id in ids {
            listeners.removeValue(forKey: id)?.closed(nil, nil, .init(code: "network", message: Self.hostLost))
        }
    }

    private struct Connection: PrototypeChannelConnection {
        let transport: PrototypeHostChannelTransport
        let id: String

        func send(_ text: String) -> Bool {
            guard transport.listeners[id] != nil, let link = transport.link else { return false }
            link.send(["type": framePrefix + "send", "connectionId": id, "data": text], id)
            return true
        }

        func close(code: Int, reason: String) {
            guard transport.listeners[id] != nil else { return }
            var frame: [String: Any] = ["type": framePrefix + "close", "connectionId": id, "code": code]
            if !reason.isEmpty { frame["reason"] = reason }
            transport.link?.send(frame, id)
            transport.end(id)
        }
    }

    private func end(_ id: String) {
        listeners[id] = nil
        link?.forget(id)
    }

    private static func error(_ value: Any?) -> PrototypeChannelError? {
        guard let fields = value as? [String: Any] else { return nil }
        return .init(
            code: fields["code"] as? String ?? "network", message: fields["message"] as? String ?? "",
            status: fields["status"] as? Int
        )
    }

    private static func openFrame(_ request: PrototypeChannelOpenRequest) -> [String: Any] {
        var frame: [String: Any] = [
            "type": framePrefix + "open", "connectionId": request.connectionID, "prototypeId": request.prototypeID,
            "channel": request.channel, "kind": request.declaration["kind"]?.stringValue ?? "",
            "url": request.declaration["url"]?.stringValue ?? "",
        ]
        let protocols = PrototypeContractValidator.strings(request.declaration["protocols"])
        if !protocols.isEmpty { frame["protocols"] = protocols }
        let headers = (request.declaration["headers"]?.objectFields ?? [:]).compactMapValues(\.stringValue)
        if !headers.isEmpty { frame["headers"] = headers }
        if let id = request.lastEventID { frame["lastEventId"] = id }
        return frame
    }
}

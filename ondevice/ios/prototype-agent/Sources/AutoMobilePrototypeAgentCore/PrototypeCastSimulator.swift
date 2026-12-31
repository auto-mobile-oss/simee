import Foundation

/// The simulated cast route (#4091): one receiver, `deviceName`, speaking this platform's `route`, and
/// the `/platform/cast` state of a session on it. It moves no media. The twin of Kotlin's
/// `PrototypeCastSimulator`.
struct PrototypeCastSimulator {
    /// The simulated receiver's name.
    static let deviceName = "Simulated TV"

    let route: String
    /// Whether a host has described routes or a session; until then there are none.
    private(set) var simulating = false
    private(set) var status = "unavailable"
    /// The player of the session, or empty.
    private(set) var player = ""
    private var device = ""
    private var volume = 1.0

    init(route: String = "airplay") { self.route = route }

    var inSession: Bool { status == "connecting" || status == "connected" }

    var state: [String: JSONValue] {
        var state: [String: JSONValue] = [
            "state": .string(status),
            "deviceName": .string(device),
            "protocols": .array(status == "notConnected" || inSession ? [.string(route)] : []),
            "player": .string(player),
            "volume": .number(volume),
        ]
        if inSession { state["protocol"] = .string(route) }
        return state
    }

    /// A connection to the receiver began: `cast.sessionStarting`.
    mutating func starting(_ player: String, device: String = PrototypeCastSimulator.deviceName) -> JSONValue {
        status = "connecting"
        self.player = player
        self.device = device
        return session()
    }

    /// The receiver has the media: `cast.sessionStarted`.
    mutating func started(positionMs: Int) -> JSONValue {
        status = "connected"
        return session(positionMs)
    }

    /// The session is over: `cast.sessionEnded`.
    mutating func ended(positionMs: Int) -> JSONValue {
        let data = session(positionMs)
        reset()
        return data
    }

    /// `cast.sessionFailed`: the player could not be cast, and no session is on.
    mutating func failed(_ player: String, reason: String) -> JSONValue {
        reset()
        return .object(["player": .string(player), "reason": .string(reason), "protocol": .string(route)])
    }

    /// `cast.remoteVolume`.
    mutating func volume(_ value: Double) -> JSONValue {
        volume = min(max(value, 0), 1)
        return .object(["volume": .number(volume)])
    }

    /// A host's `cast.*` event: it must carry what a real one does and follow from the state now.
    /// Returns the data the event delivers; a refusal leaves the state untouched.
    mutating func simulate(_ event: String, _ data: JSONValue) throws -> JSONValue {
        guard let decoded = PrototypeCastEvents.decode(event, data) else {
            throw PrototypeSimulationRefusal(message: "\(event) has no such data")
        }
        let fields = decoded.data
        if let asked = fields["protocol"]?.stringValue {
            try require(asked == route, "this platform casts with \(route), not \(asked)")
        }
        let named = fields["player"]?.stringValue ?? ""
        let another = inSession && !named.isEmpty && named != player
        switch decoded.name {
        case "routesChanged":
            try routes(fields["state"]?.stringValue ?? "", fields["routeCount"]?.numberValue ?? 0)
        case "sessionStarting":
            try require(!inSession, "a session is on: end it first")
            _ = starting(named, device: fields["deviceName"]?.stringValue ?? "")
        case "sessionStarted":
            try require(!another, "the session is \(player)'s")
            status = "connected"
            player = named
            device = fields["deviceName"]?.stringValue ?? ""
        case "sessionEnded":
            try require(inSession && !another, "there is no session of \(named) to end")
            reset()
        case "sessionFailed":
            try require(!another, "the session is \(player)'s")
            if inSession { reset() }
        case "remoteVolume":
            try require(status == "connected", "no receiver is connected")
            volume = fields["volume"]?.numberValue ?? volume
        default: break
        }
        simulating = true
        return data
    }

    private mutating func routes(_ next: String, _ count: Double) throws {
        if inSession {
            try require(
                next == status && count >= 1,
                "a session is on: end it with cast.sessionEnded or cast.sessionFailed first"
            )
            return
        }
        try require(next != "connecting" && next != "connected", "\(next) follows from a session event")
        try require(
            next == "notConnected" ? count >= 1 : count == 0,
            "routeCount is at least 1 when notConnected, and 0 otherwise"
        )
        status = next
    }

    private mutating func reset() {
        status = "notConnected"
        player = ""
        device = ""
    }

    private func session(_ positionMs: Int? = nil) -> JSONValue {
        var data: [String: JSONValue] = [
            "player": .string(player), "protocol": .string(route), "deviceName": .string(device),
        ]
        if let positionMs { data["positionMs"] = .number(Double(positionMs)) }
        return .object(data)
    }

    private func require(_ condition: Bool, _ message: String) throws {
        guard condition else { throw PrototypeSimulationRefusal(message: message) }
    }
}

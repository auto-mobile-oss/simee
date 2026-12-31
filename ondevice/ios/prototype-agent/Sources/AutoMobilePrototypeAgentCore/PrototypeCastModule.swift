import Foundation

/// The `cast` module (#4091), the twin of Kotlin's `PrototypeCastModule`, with the simulated route only:
/// no Google Cast or AirPlay sender. It has no receiver until a host describes one with a simulated
/// `cast.*` event; from then on a `castButton` connects to `PrototypeCastSimulator.deviceName`, the
/// `media` module's player plays on it (a clock, no picture and no network), and the contract's events and
/// state follow. Each presentation has a session of its own.
@MainActor
final class PrototypeCastModule: PrototypeSimulatedModule {
    /// How long the simulated receiver takes to connect.
    nonisolated static let connectMs = 500

    let name = "cast"
    let capability = "prototype_platform_cast_v1"
    let supportsSimulation = true

    private var simulator = PrototypeCastSimulator()
    private var carried: JSONValue?
    private var connecting: Task<Void, Never>?
    private var subscribers: [Int: AsyncStream<PlatformEvent>.Continuation] = [:]
    private var nextSubscriber = 0
    private let wait: @Sendable (Int) async -> Void
    /// The presentation's players; without them a press does nothing.
    private weak var media: PrototypeMediaModule?

    init(wait: @escaping @Sendable (Int) async -> Void = {
        try? await Task.sleep(nanoseconds: UInt64($0) * 1_000_000)
    }) {
        self.wait = wait
    }

    func forPresentation() -> PrototypeCastModule { PrototypeCastModule(wait: wait) }

    func use(_ media: PrototypeMediaModule) {
        self.media = media
        media.onCastLost = { [weak self] player in
            guard let self, player == simulator.player else { return }
            disconnect()
        }
    }

    var simulating: Bool { simulator.simulating }
    var state: [String: JSONValue] { simulator.state }
    func availability() -> PlatformAvailability {
        simulating ? .ready : .unavailable(PrototypePlatformReport.Reason.hardwareUnavailable.rawValue)
    }

    var events: AsyncStream<PlatformEvent> {
        let (stream, continuation) = AsyncStream.makeStream(
            of: PlatformEvent.self, bufferingPolicy: .bufferingNewest(16)
        )
        let id = nextSubscriber
        nextSubscriber += 1
        subscribers[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor in self?.subscribers[id] = nil }
        }
        return stream
    }

    /// The `castButton` of `player`: it connects the player, or ends the session there is.
    func press(_ player: String) {
        if simulator.inSession { return disconnect() }
        guard simulator.status == "notConnected", let castable = media?.castable(player) else { return }
        guard castable else {
            return send("sessionFailed", simulator.failed(player, reason: "media_not_castable"))
        }
        send("sessionStarting", simulator.starting(player))
        let wait = wait
        connecting = Task { [weak self] in
            await wait(Self.connectMs)
            guard !Task.isCancelled, let self else { return }
            let position = media?.startCast(simulator.player) ?? 0
            send("sessionStarted", simulator.started(positionMs: position))
        }
    }

    private func disconnect(pause: Bool = false) {
        guard simulator.inSession else { return }
        connecting?.cancel()
        let position = media?.endCast(simulator.player, pause: pause) ?? 0
        send("sessionEnded", simulator.ended(positionMs: position))
    }

    private func send(_ event: String, _ data: JSONValue) {
        for subscriber in subscribers.values {
            subscriber.yield(PlatformEvent(event: "\(name).\(event)", data: data))
        }
    }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        switch call.call {
        case "cast.disconnect": disconnect()
        case "cast.stop": disconnect(pause: true)
        case "cast.setVolume":
            guard simulator.status == "connected" else { return .failure(.unavailable, "no receiver is connected") }
            send("remoteVolume", simulator.volume(call.args["volume"]?.numberValue ?? 1))
        default: return .failure(.unsupported, "\(call.call) isn't a cast call")
        }
        return .success(.object([:]))
    }

    func refusal(_ event: PlatformEvent) -> String? {
        var trial = simulator
        do { _ = try trial.simulate(event.event, event.data) }
        catch { return PrototypePlatformSimulation.message(error) }
        if event.event == "cast.sessionStarting" || event.event == "cast.sessionStarted",
           let player = event.data.objectFields?["player"]?.stringValue, media?.castable(player) == nil
        {
            return "unknown_player: \(player)"
        }
        return nil
    }

    func simulate(_ event: PlatformEvent) -> Bool {
        let before = simulator.player
        do { carried = try simulator.simulate(event.event, event.data) }
        catch { return false }
        connecting?.cancel()
        switch event.event {
        case "cast.sessionStarted":
            _ = media?.startCast(simulator.player)
            if let position = event.data.objectFields?["positionMs"]?.numberValue {
                media?.seekCast(simulator.player, to: Int(position))
            }
        case "cast.sessionEnded", "cast.sessionFailed":
            if !before.isEmpty, !simulator.inSession { _ = media?.endCast(before, pause: false) }
        default: break
        }
        return true
    }

    func delivered(_: PlatformEvent) -> JSONValue? { carried }

    func clearSimulation() {
        connecting?.cancel()
        if simulator.inSession { _ = media?.endCast(simulator.player, pause: true) }
        simulator = PrototypeCastSimulator()
        carried = nil
    }

    func stop() {
        clearSimulation()
        subscribers.values.forEach { $0.finish() }
        subscribers = [:]
    }
}

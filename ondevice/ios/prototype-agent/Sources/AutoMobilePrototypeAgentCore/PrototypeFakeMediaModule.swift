import Foundation

/// The `media` module of the injected agent (#4087), the twin of Android's `FakeMediaPlatformModule`.
/// Players run on the deterministic `PrototypeFakeMediaEngine`, so a host can drive `media.*` calls and
/// `prototype simulate` media events with no real player. Nothing decodes: every player loads paused at 0
/// with a fixed `fakeDurationMs` length (a queue's items their own `durationMs`), and time moves only
/// through a simulated event's `advanceMs`.
///
/// Each presentation has its own copy, loaded with its spec's `media.players`.
@MainActor
final class PrototypeFakeMediaModule: PrototypePlatformModule {
    /// Every fake player's length, so `advanceMs` can play it to its end.
    nonisolated static let fakeDurationMs = 60000
    nonisolated static let queueCapability = "prototype_platform_media_queue_v1"

    let name = "media"
    let capability = "prototype_platform_media_v1"
    let supportsSimulation = true

    private var subscribers: [Int: AsyncStream<PlatformEvent>.Continuation] = [:]
    private var nextSubscriber = 0
    /// The shown prototype: another one's players start over, even under the same ids.
    private var prototypeId: String?
    private let engine = PrototypeFakeMediaEngine()
    /// Engine events already turned into platform events (or swallowed by a simulation).
    private var reported = 0
    private var captions: [String: String] = [:]
    /// Each queued player's items as last given to the engine.
    private var queues: [String: [PrototypeFakeMediaEngine.Item]] = [:]

    /// A fresh stream per subscription: a cancelled iterator ends its own stream for good.
    var events: AsyncStream<PlatformEvent> {
        let (stream, continuation) = AsyncStream.makeStream(
            of: PlatformEvent.self, bufferingPolicy: .bufferingNewest(64)
        )
        let id = nextSubscriber
        nextSubscriber += 1
        subscribers[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor in self?.subscribers[id] = nil }
        }
        return stream
    }

    func availability() -> PlatformAvailability { .ready }

    /// A fresh copy: the players of one presentation are its own.
    func forPresentation() -> PrototypeFakeMediaModule { PrototypeFakeMediaModule() }

    /// Loads the spec's players that are new, releases the ones it no longer declares, and gives a
    /// queued player the items its `/data` array has now. Returns whether `/platform/media` changed.
    @discardableResult
    func configure(prototypeId: String?, media: JSONValue?, data: [String: JSONValue]?) -> Bool {
        let before = state
        let declared = media?.objectFields?["players"]?.objectFields ?? [:]
        let replaced = prototypeId != self.prototypeId
        self.prototypeId = prototypeId
        for (id, _) in engine.snapshot() where replaced || declared[id] == nil {
            _ = engine.release(id)
            captions[id] = nil
            queues[id] = nil
        }
        for (id, player) in declared.sorted(by: { $0.key < $1.key }) {
            guard let declaration = player.objectFields else { continue }
            let items = declaration["queue"]?.stringValue.map { Self.items($0, data) }
            let loaded = engine.snapshot().first { $0.id == id }?.state
            if loaded == nil || (loaded?.queue == nil) != (items == nil) {
                if let items { engine.loadQueue(id, items: items) }
                else { engine.load(id, durationMs: Self.fakeDurationMs, loop: declaration["loop"] == .bool(true)) }
                reported = engine.events.count
            } else if let items, items != queues[id] {
                _ = engine.syncQueue(id, items: items)
            }
            queues[id] = items
        }
        emit(drain())
        return state != before
    }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        guard let player = call.args["player"]?.stringValue else { return Self.missing("player") }
        guard let current = engine.snapshot().first(where: { $0.id == player })?.state else {
            return .failure(.invalidArgs, "unknown_player: \(player)")
        }
        let result = apply(call, player, current)
        emit(drain())
        return result
    }

    /// `media.statusChanged | ended | error {player, status?, code?, advanceMs?}`; a
    /// `media.statusChanged` with `advanceMs` and no `status` only moves the clock. The runtime delivers
    /// the simulated event itself, so what the engine reports for it is not sent. What it causes besides
    /// is: an item change, or a player that ends as the clock moves.
    func simulate(_ event: PlatformEvent) -> Bool {
        guard let data = event.data.objectFields, let player = data["player"]?.stringValue else { return false }
        let from = reported
        let failure = engine.simulate(.init(
            event: event.event,
            player: player,
            status: data["status"]?.stringValue,
            code: data["code"]?.stringValue,
            advanceMs: Self.integer(data["advanceMs"])
        ))
        guard failure == nil else { return false }
        let byClock = engine.clockEvents - from
        emit(drain().enumerated().filter { index, caused in
            caused.event == "media.itemChanged" || (index < byClock && caused.event != event.event)
        }.map(\.element))
        return true
    }

    /// `{players: {<id>: {playing, positionMs, …}}}`.
    var state: [String: JSONValue] {
        let players = engine.snapshot().map { id, player -> (String, JSONValue) in
            var fields: [String: JSONValue] = [
                "playing": .bool(player.playing),
                "positionMs": .number(Double(player.positionMs)),
                "durationMs": .number(Double(player.durationMs)),
                "buffering": .bool(player.buffering),
                "status": .string(player.status),
                "captionTrack": .string(captions[id] ?? ""),
                "rate": .number(player.rate),
            ]
            if let error = player.error { fields["error"] = .string(error) }
            if let queue = player.queue {
                fields["currentItemId"] = .string(queue.currentItemId)
                fields["currentIndex"] = .number(Double(queue.currentIndex))
                fields["shuffle"] = .bool(queue.shuffle)
                fields["repeat"] = .string(queue.repeatMode)
                fields["sleepRemainingMs"] = .number(Double(queue.sleepRemainingMs ?? 0))
            }
            return (id, .object(fields))
        }
        return ["players": .object(Dictionary(uniqueKeysWithValues: players))]
    }

    private func apply(
        _ call: PlatformCall, _ player: String, _ current: PrototypeFakeMediaEngine.State
    )
        -> PlatformCallResult
    {
        let args = call.args
        switch call.call {
        case "media.play": return Self.result(engine.play(player))
        case "media.pause": return Self.result(engine.pause(player))
        case "media.toggle": return Self.result(current.playing ? engine.pause(player) : engine.play(player))
        case "media.stop": return Self.result(engine.pause(player) ?? engine.seek(player, positionMs: 0))
        case "media.seek":
            guard let position = Self.integer(args["positionMs"]) else { return Self.missing("positionMs") }
            return Self.result(engine.seek(player, positionMs: position))
        case "media.seekBy":
            guard let delta = Self.integer(args["deltaMs"]) else { return Self.missing("deltaMs") }
            return Self.result(engine.seek(player, positionMs: current.positionMs + delta))
        case "media.setRate":
            guard case let .number(rate)? = args["rate"] else { return Self.missing("rate") }
            return Self.result(engine.setRate(player, rate))
        case "media.setCaptions":
            guard let track = args["track"]?.stringValue else { return Self.missing("track") }
            captions[player] = track
            return .success(.object([:]))
        // Accepted so specs exercise them; the fake has no volume, mute or loop output.
        case "media.setVolume", "media.setMuted", "media.setLoop": return .success(.object([:]))
        default: return queueCall(call.call, player, args)
        }
    }

    private func queueCall(_ call: String, _ player: String, _ args: [String: JSONValue]) -> PlatformCallResult {
        let operation: PrototypeQueue.Op
        switch call {
        case "media.next": operation = .next
        case "media.previous": operation = .previous
        case "media.skipTo":
            guard let item = args["itemId"]?.stringValue else { return Self.missing("itemId") }
            operation = .skipTo(itemId: item)
        case "media.setShuffle":
            guard case let .bool(shuffle)? = args["shuffle"] else { return Self.missing("shuffle") }
            operation = .setShuffle(shuffle)
        case "media.setRepeat":
            guard let mode = args["repeat"]?.stringValue.flatMap(PrototypeQueue.Repeat.init(rawValue:)) else {
                return Self.missing("repeat")
            }
            operation = .setRepeat(mode)
        case "media.setSleepTimer":
            guard let timer = args["timer"]?.objectFields else { return Self.missing("timer") }
            operation = .setSleepTimer(
                ms: Int64(Self.integer(timer["ms"]) ?? 0), endOfItem: timer["endOfItem"] != nil
            )
        default: return .failure(.unsupported, "\(call) is not a media call here")
        }
        return Self.result(engine.queue(player, operation))
    }

    /// Engine events since the last drain, as platform events.
    private func drain() -> [PlatformEvent] {
        defer { reported = engine.events.count }
        return engine.events.dropFirst(reported).map { PlatformEvent(event: $0.name, data: .object($0.payload)) }
    }

    private func emit(_ events: [PlatformEvent]) {
        for event in events {
            subscribers.values.forEach { $0.yield(event) }
        }
    }

    /// The items at `pointer` (`/data/...`); one without a `durationMs` lasts `fakeDurationMs`.
    private static func items(_ pointer: String, _ data: [String: JSONValue]?) -> [PrototypeFakeMediaEngine.Item] {
        guard let pointer = PrototypeDataWrite.pointer(ofPath: pointer),
              case let .array(items)? = PrototypeDataPointer.resolve(data, pointer: pointer)
        else { return [] }
        return items.compactMap { item in
            guard let fields = item.objectFields, let id = fields["id"]?.stringValue else { return nil }
            return .init(id: id, durationMs: integer(fields["durationMs"]) ?? fakeDurationMs)
        }
    }

    private static func integer(_ value: JSONValue?) -> Int? {
        guard case let .number(number)? = value else { return nil }
        return Int(exactly: number.rounded(.towardZero))
    }

    private static func result(_ failure: PrototypeFakeMediaEngine.Failure?) -> PlatformCallResult {
        failure.map { .failure(.invalidArgs, $0.rawValue) } ?? .success(.object([:]))
    }

    private static func missing(_ argument: String) -> PlatformCallResult {
        .failure(.invalidArgs, "media calls require \(argument)")
    }
}

extension PrototypeFakeMediaModule: PrototypePlatformReportModeSource {
    var platformReportMode: PrototypePlatformReport.Mode? { .fake }
}

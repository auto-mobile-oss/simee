import Foundation

/// The deterministic fake media engine (#14257), the twin of TypeScript's and Kotlin's
/// `PrototypeFakeMediaEngine`. All three replay `test/fixtures/prototype-media-sim`.
///
/// Nothing decodes. Time is virtual: it moves only when the runtime's injected clock calls `advance`,
/// so a playing player's position, end of media and looping are exact. `simulate` applies a `media.*`
/// event from `prototype simulate`. Events are reported only on status or `playing` transitions, never
/// on position ticks, and `buffering` stalls the playhead without one.
///
/// A player with a queue plays its items by `PrototypeQueue`'s rules: an item that ends moves to the
/// next one and reports `media.itemChanged`, and only the last one ends the player. The playhead moves
/// at the player's rate; a sleep timer counts the clock itself.
final class PrototypeFakeMediaEngine {
    /// One player's `/platform/media/players/<id>` state; `error` is set only in `error`.
    struct State: Equatable, Sendable {
        var playing: Bool
        var positionMs: Int
        var durationMs: Int
        var buffering: Bool
        var status: String
        var error: String?
        var rate = 1.0
        /// Set only for a player with a queue.
        var queue: Queue?
    }

    /// A queued player's part of its state; `currentItemId` is empty when the queue is.
    struct Queue: Equatable, Sendable {
        var currentItemId: String
        var currentIndex: Int
        var shuffle: Bool
        var repeatMode: String
        var sleepRemainingMs: Int?
    }

    /// One queue item; `durationMs` is `-1` when its source has no known end.
    struct Item: Equatable, Sendable {
        let id: String
        let durationMs: Int
    }

    struct Event: Equatable, Sendable {
        let name: String
        let payload: [String: JSONValue]
    }

    struct SimRequest: Equatable, Sendable {
        let event: String
        let player: String
        /// `media.statusChanged` only; without one, a request with `advanceMs` only moves the clock.
        var status: String?
        /// Required when the event drives the player into `error`.
        var code: String?
        /// Advance the virtual clock by this much before applying the event.
        var advanceMs: Int?
    }

    enum Failure: String, Error, Equatable, Sendable {
        case unknownPlayer = "unknown_player"
        case invalidArgs = "invalid_args"
        /// A queue call on a player whose spec gives it one `source`.
        case noQueue = "no_queue"
        case itemNotFound = "item_not_found"
    }

    /// How many queue items one `advance` can end.
    static let maxEndsPerAdvance = 64

    /// The statuses `media.statusChanged` can drive a fake player into.
    static let simStatuses = [buffering, ready, ended, error]

    /// The media module's stable error codes, from the contract's `/platform/media` state.
    static let errorCodes: [String] = {
        let values = PrototypeContractValidator.platformModules["media"]?.objectFields?["state"]?
            .objectFields?["error"]?.objectFields?["value"]?.objectFields?["values"]
        guard case let .array(items)? = values else { return [] }
        return items.compactMap(\.stringValue)
    }()

    private static let buffering = "buffering"
    fileprivate static let ready = "ready"
    fileprivate static let ended = "ended"
    private static let error = "error"

    private struct Player {
        var state: State
        let loop: Bool
        var queue: PrototypeQueue.State?
        /// By the id's UTF-16 code units, which is how `PrototypeQueue` compares ids.
        var durations: [[UInt16]: Int] = [:]

        /// Mirror `queue` into the player's state; a new item starts ready, with its own length.
        mutating func show(_ queue: PrototypeQueue.State, itemChanged: Bool = false) {
            self.queue = queue
            if itemChanged {
                state.buffering = false
                state.status = PrototypeFakeMediaEngine.ready
                state.error = nil
            }
            let position = Int(queue.positionMs)
            // Restarting an item that had ended makes it playable again.
            if state.status == PrototypeFakeMediaEngine.ended, position < state.positionMs {
                state.status = PrototypeFakeMediaEngine.ready
            }
            state.playing = queue.playing
            state.positionMs = position
            state.durationMs = queue.currentItemId.map { durations[Array($0.utf16)] ?? -1 } ?? 0
            state.queue = Queue(
                currentItemId: queue.currentItemId ?? "",
                currentIndex: queue.currentIndex,
                shuffle: queue.shuffle,
                repeatMode: queue.repeatMode.rawValue,
                sleepRemainingMs: queue.sleepRemainingMs.map { Int($0) }
            )
        }
    }

    /// Always the first choice, so a shuffle comes out the same every time.
    struct FirstChoice: PrototypeQueueRandom {
        func nextInt(_: Int) -> Int { 0 }
    }

    private let random: any PrototypeQueueRandom
    private var order: [String] = []
    private var players: [String: Player] = [:]
    private(set) var events: [Event] = []
    /// How many of `events` there were once the last `simulate` had moved the clock.
    private(set) var clockEvents = 0

    init(random: any PrototypeQueueRandom = FirstChoice()) { self.random = random }

    /// `/platform/media/players`: every loaded player's state, in load order.
    func snapshot() -> [(id: String, state: State)] {
        order.compactMap { id in players[id].map { (id: id, state: $0.state) } }
    }

    /// Load a player paused at 0; `durationMs` is `-1` when the source has no known end.
    func load(_ player: String, durationMs: Int, loop: Bool = false) {
        let state = State(playing: false, positionMs: 0, durationMs: durationMs, buffering: false, status: Self.ready)
        if players[player] == nil { order.append(player) }
        players[player] = Player(state: state, loop: loop)
        statusChanged(player, state)
    }

    /// Load a queued player paused at 0 on its first item.
    func loadQueue(_ player: String, items: [Item]) {
        let state = State(playing: false, positionMs: 0, durationMs: 0, buffering: false, status: Self.ready)
        var entry = Player(state: state, loop: false)
        entry.durations = Self.durations(items)
        entry.show(PrototypeQueue.start(items.map(\.id)))
        if players[player] == nil { order.append(player) }
        players[player] = entry
        statusChanged(player, entry.state)
    }

    /// A data action edited the queue: keep playing the current item, or move on if it is gone.
    func syncQueue(_ player: String, items: [Item]) -> Failure? {
        guard let entry = players[player] else { return .unknownPlayer }
        guard entry.queue != nil else { return .noQueue }
        players[player]?.durations = Self.durations(items)
        return queue(player, .sync(items: items.map(\.id)))
    }

    /// `media.next`, `previous`, `skipTo`, `setShuffle`, `setRepeat` and `setSleepTimer`.
    func queue(_ player: String, _ op: PrototypeQueue.Op) -> Failure? {
        guard var entry = players[player] else { return .unknownPlayer }
        guard var queue = entry.queue else { return .noQueue }
        let before = entry.state
        queue.playing = before.playing
        queue.positionMs = Int64(before.positionMs)
        let result = PrototypeQueue.apply(queue, op, random: random)
        if result.error != nil { return .itemNotFound }
        entry.show(result.state, itemChanged: result.itemChanged)
        players[player] = entry
        let after = entry.state
        if before.status != after.status || before.playing != after.playing { statusChanged(player, after) }
        if result.itemChanged, let shown = after.queue {
            events.append(Event(name: "media.itemChanged", payload: [
                "player": .string(player),
                "itemId": .string(shown.currentItemId),
                "index": .number(Double(shown.currentIndex)),
            ]))
        }
        return nil
    }

    /// Playback speed; the playhead moves by this much of the clock.
    func setRate(_ player: String, _ rate: Double) -> Failure? {
        guard rate.isFinite, rate > 0 else { return .invalidArgs }
        return update(player) { $0.rate = rate }
    }

    private static func durations(_ items: [Item]) -> [[UInt16]: Int] {
        Dictionary(items.map { (Array($0.id.utf16), $0.durationMs) }) { _, last in last }
    }

    func play(_ player: String) -> Failure? {
        update(player) { state in
            if state.status == Self.error { return }
            if state.status == Self.ended {
                state.positionMs = 0
                state.status = Self.ready
            }
            state.playing = true
        }
    }

    func pause(_ player: String) -> Failure? {
        update(player) { $0.playing = false }
    }

    func seek(_ player: String, positionMs: Int) -> Failure? {
        update(player) { state in
            if state.status == Self.error { return }
            let end = state.durationMs >= 0 ? state.durationMs : Int.max
            state.positionMs = min(max(0, positionMs), end)
            if state.status == Self.ended, state.positionMs < end { state.status = Self.ready }
        }
    }

    /// Move the virtual clock: playing, ready, non-buffering players advance, end or loop, and sleep
    /// timers count down.
    func advance(_ ms: Int) {
        for id in order {
            guard let entry = players[id] else { continue }
            if entry.queue == nil { advanceSource(id, entry, ms) } else { advanceQueue(id, ms) }
        }
    }

    private func advanceSource(_ id: String, _ entry: Player, _ ms: Int) {
        let state = entry.state
        guard Self.running(state) else { return }
        let position = state.positionMs + Self.played(state, ms)
        if state.durationMs < 0 || position < state.durationMs {
            players[id]?.state.positionMs = position
        } else if entry.loop {
            players[id]?.state.positionMs = state.durationMs == 0 ? 0 : position % state.durationMs
        } else {
            players[id]?.state.positionMs = position
            end(id)
        }
    }

    /// Play through as many items as `ms` covers, stopping where the sleep timer runs out. At most
    /// `maxEndsPerAdvance` items end in one call, so a queue of very short items that repeats can't
    /// hold the caller; the time left over isn't played.
    private func advanceQueue(_ id: String, _ ms: Int) {
        var left = ms
        var ends = 0
        while ends < Self.maxEndsPerAdvance, let state = players[id]?.state {
            let running = Self.running(state)
            let toEnd = running ? Self.untilEnd(state) : nil
            let step = [left, toEnd, state.queue?.sleepRemainingMs].compactMap(\.self).min() ?? left
            if running {
                players[id]?.state.positionMs = step == toEnd
                    ? state.durationMs
                    : state.positionMs + Self.played(state, step)
            }
            if step > 0 { _ = queue(id, .advance(ms: Int64(step))) }
            left -= step
            // The timer wins when it runs out as the item ends: the player is paused at the end.
            if step == toEnd, players[id]?.state.playing == true {
                endItem(id)
                ends += 1
            } else if left == 0 {
                return
            }
        }
    }

    /// The current item played to its end: the queue moves on, repeats it, pauses or is over.
    private func endItem(_ id: String) {
        guard var playing = players[id]?.queue else { return }
        playing.playing = true
        let stops = !PrototypeQueue.apply(playing, .ended, random: random).state.playing
        if stops, playing.sleep != .endOfItem { end(id) } else { _ = queue(id, .ended) }
    }

    private static func running(_ state: State) -> Bool {
        state.playing && !state.buffering && state.status == ready
    }

    /// How far the playhead moves in `ms` of the clock.
    private static func played(_ state: State, _ ms: Int) -> Int {
        Int((Double(ms) * state.rate).rounded(.down))
    }

    /// The clock time to the end of the item, or nil when it has none.
    private static func untilEnd(_ state: State) -> Int? {
        guard state.durationMs >= 0 else { return nil }
        return Int((Double(max(0, state.durationMs - state.positionMs)) / state.rate).rounded(.up))
    }

    func simulate(_ request: SimRequest) -> Failure? {
        guard players[request.player] != nil else { return .unknownPlayer }
        if let advanceMs = request.advanceMs, advanceMs < 0 { return .invalidArgs }
        if request.event == "media.statusChanged", request.status == nil, request.code == nil,
           let advanceMs = request.advanceMs
        {
            advance(advanceMs)
            clockEvents = events.count
            return nil
        }
        let status: String? = switch request.event {
        case "media.ended": Self.ended
        case "media.error": Self.error
        case "media.statusChanged": request.status.flatMap { Self.simStatuses.contains($0) ? $0 : nil }
        default: nil
        }
        guard let status, status != Self.error || Self.errorCodes.contains(request.code ?? "") else {
            return .invalidArgs
        }
        if let advanceMs = request.advanceMs { advance(advanceMs) }
        clockEvents = events.count
        switch status {
        case Self.buffering:
            players[request.player]?.state.buffering = true
        case Self.ready:
            _ = update(request.player) { state in
                state.buffering = false
                state.status = Self.ready
                state.error = nil
            }
        case Self.ended:
            players[request.player]?.state.buffering = false
            if let entry = players[request.player], entry.queue != nil, entry.state.status != Self.ended {
                // The host ends the current item, playing or not.
                if entry.state.durationMs >= 0 {
                    players[request.player]?.state.positionMs = entry.state.durationMs
                }
                endItem(request.player)
            } else {
                end(request.player)
            }
        default:
            fail(request.player, code: request.code ?? "")
        }
        return nil
    }

    func release(_ player: String) -> Failure? {
        guard players.removeValue(forKey: player) != nil else { return .unknownPlayer }
        order.removeAll { $0 == player }
        return nil
    }

    private func update(_ player: String, _ change: (inout State) -> Void) -> Failure? {
        guard let before = players[player]?.state else { return .unknownPlayer }
        var after = before
        change(&after)
        players[player]?.state = after
        if before.status != after.status || before.playing != after.playing {
            statusChanged(player, after)
        }
        return nil
    }

    private func end(_ player: String) {
        let wasEnded = players[player]?.state.status == Self.ended
        _ = update(player) { state in
            state.playing = false
            if state.durationMs >= 0 { state.positionMs = state.durationMs }
            state.status = Self.ended
            state.error = nil
        }
        if !wasEnded { events.append(Event(name: "media.ended", payload: ["player": .string(player)])) }
    }

    private func fail(_ player: String, code: String) {
        let state = players[player]?.state
        let unchanged = state?.status == Self.error && state?.error == code
        _ = update(player) { state in
            state.playing = false
            state.buffering = false
            state.status = Self.error
            state.error = code
        }
        if !unchanged {
            events.append(Event(name: "media.error", payload: ["player": .string(player), "code": .string(code)]))
        }
    }

    private func statusChanged(_ player: String, _ state: State) {
        events.append(Event(name: "media.statusChanged", payload: [
            "player": .string(player),
            "status": .string(state.status),
            "playing": .bool(state.playing),
            "positionMs": .number(Double(state.positionMs)),
        ]))
    }
}

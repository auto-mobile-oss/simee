@testable import AutoMobilePrototypeAgentCore
import Foundation
import XCTest

/// Replays the scripts Kotlin's `PrototypeFakeMediaEngineTest` replays.
final class PrototypeFakeMediaEngineTests: XCTestCase {
    private func scripts() throws -> [JSONValue] {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("test/fixtures/prototype-media-sim/scripts.json")
        return try JSONDecoder().decode([JSONValue].self, from: Data(contentsOf: url))
    }

    func testSharedScriptsProduceTheSameEventsAndState() throws {
        let scripts = try scripts()
        XCTAssertFalse(scripts.isEmpty)
        for script in scripts {
            let fields = try XCTUnwrap(script.objectFields)
            let name = fields["name"]?.stringValue ?? ""
            let engine = PrototypeFakeMediaEngine()
            for step in try list(fields["steps"]) {
                let step = try XCTUnwrap(step.objectFields)
                XCTAssertEqual(try run(engine, step)?.rawValue, step["error"]?.stringValue, "\(name): \(step)")
            }
            let expected = try XCTUnwrap(fields["expected"]?.objectFields)
            let events = try list(expected["events"]).map { event in
                PrototypeFakeMediaEngine.Event(
                    name: event.objectFields?["name"]?.stringValue ?? "",
                    payload: event.objectFields?["payload"]?.objectFields ?? [:]
                )
            }
            XCTAssertEqual(engine.events, events, name)
            let players = try XCTUnwrap(expected["state"]?.objectFields?["players"]?.objectFields)
            let shown = Dictionary(uniqueKeysWithValues: engine.snapshot().map { ($0.id, $0.state) })
            XCTAssertEqual(shown, try players.mapValues { try state(XCTUnwrap($0.objectFields)) }, name)
        }
    }

    func testARepeatingQueueOfEmptyItemsStopsInsteadOfHoldingTheClock() {
        let engine = PrototypeFakeMediaEngine()
        engine.loadQueue("main", items: ["a", "b"].map { .init(id: $0, durationMs: 0) })
        XCTAssertNil(engine.queue("main", .setRepeat(.all)))
        XCTAssertNil(engine.play("main"))
        engine.advance(1000)
        XCTAssertEqual(
            engine.events.count(where: { $0.name == "media.itemChanged" }),
            PrototypeFakeMediaEngine.maxEndsPerAdvance
        )
    }

    private func run(
        _ engine: PrototypeFakeMediaEngine, _ step: [String: JSONValue]
    )
        throws -> PrototypeFakeMediaEngine.Failure?
    {
        let player = step["player"]?.stringValue ?? ""
        switch step["op"]?.stringValue {
        case "load":
            try engine.load(player, durationMs: integer(step["durationMs"]), loop: step["loop"] == .bool(true))
            return nil
        case "loadQueue":
            try engine.loadQueue(player, items: items(step))
            return nil
        case "advance":
            try engine.advance(integer(step["ms"]))
            return nil
        case "syncQueue": return try engine.syncQueue(player, items: items(step))
        case "play": return engine.play(player)
        case "pause": return engine.pause(player)
        case "seek": return try engine.seek(player, positionMs: integer(step["positionMs"]))
        case "release": return engine.release(player)
        case "setRate": return try engine.setRate(player, number(step["rate"]))
        case "simulate":
            let data = step["data"]?.objectFields ?? [:]
            return try engine.simulate(.init(
                event: step["event"]?.stringValue ?? "",
                player: data["player"]?.stringValue ?? "",
                status: data["status"]?.stringValue,
                code: data["code"]?.stringValue,
                advanceMs: data["advanceMs"].map(integer)
            ))
        default: return try engine.queue(player, queueOp(step))
        }
    }

    private func queueOp(_ step: [String: JSONValue]) throws -> PrototypeQueue.Op {
        switch step["op"]?.stringValue {
        case "next": .next
        case "previous": .previous
        case "skipTo": .skipTo(itemId: step["itemId"]?.stringValue ?? "")
        case "setShuffle": .setShuffle(step["shuffle"] == .bool(true))
        case "setRepeat":
            try .setRepeat(XCTUnwrap(PrototypeQueue.Repeat(rawValue: step["repeat"]?.stringValue ?? "")))
        case "setSleepTimer":
            try .setSleepTimer(ms: Int64(step["ms"].map(integer) ?? 0), endOfItem: step["endOfItem"] != nil)
        default: throw XCTSkip("the script has an op this test doesn't know: \(step)")
        }
    }

    private func items(_ step: [String: JSONValue]) throws -> [PrototypeFakeMediaEngine.Item] {
        try list(step["items"]).map {
            try .init(id: $0.objectFields?["id"]?.stringValue ?? "", durationMs: integer($0.objectFields?["durationMs"]))
        }
    }

    private func state(_ json: [String: JSONValue]) throws -> PrototypeFakeMediaEngine.State {
        let queue: PrototypeFakeMediaEngine.Queue? = try json["currentItemId"]?.stringValue.map {
            try .init(
                currentItemId: $0,
                currentIndex: integer(json["currentIndex"]),
                shuffle: json["shuffle"] == .bool(true),
                repeatMode: json["repeat"]?.stringValue ?? "",
                sleepRemainingMs: json["sleepRemainingMs"].map(integer)
            )
        }
        return try .init(
            playing: json["playing"] == .bool(true),
            positionMs: integer(json["positionMs"]),
            durationMs: integer(json["durationMs"]),
            buffering: json["buffering"] == .bool(true),
            status: json["status"]?.stringValue ?? "",
            error: json["error"]?.stringValue,
            rate: json["rate"].map(number) ?? 1,
            queue: queue
        )
    }

    private func list(_ value: JSONValue?) throws -> [JSONValue] {
        guard case let .array(items)? = value else { return try XCTUnwrap(nil, "not an array") }
        return items
    }

    private func number(_ value: JSONValue?) throws -> Double {
        guard case let .number(number)? = value else { return try XCTUnwrap(nil, "not a number") }
        return number
    }

    private func integer(_ value: JSONValue?) throws -> Int { try Int(number(value)) }
}

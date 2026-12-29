@testable import AutoMobilePrototypeAgentCore
import XCTest

@MainActor
final class PrototypeFakeMediaModuleTests: XCTestCase {
    private static let items = #"""
    [{"id":"one","title":"One","durationMs":1000,"source":{"sample":"tone440"}},
     {"id":"two","title":"Two","durationMs":1000,"source":{"sample":"silence"}},
     {"id":"three","title":"Three","durationMs":1000,"source":{"sample":"tone440"}}]
    """#

    private func spec(_ items: String = items, id: String = "player") throws -> PrototypeSpec {
        try decodeSpec("""
        {"id":"\(id)","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media"]},
         "data":{"queue":\(items)},
         "media":{"players":{"main":{"kind":"audio","queue":"/data/queue"}}},
         "root":{"type":"text","text":"x"}}
        """)
    }

    private func registry() -> PrototypePlatformRegistry {
        PrototypePlatformRegistry(modules: [PrototypeFakeMediaModule()]).forPresentation()
    }

    private func player(_ registry: PrototypePlatformRegistry) -> [String: JSONValue] {
        registry.snapshot["media"]?.objectFields?["players"]?.objectFields?["main"]?.objectFields ?? [:]
    }

    private func call(
        _ registry: PrototypePlatformRegistry, _ name: String, _ args: [String: JSONValue] = [:]
    )
        async throws -> PlatformCallResult
    {
        let module = try XCTUnwrap(registry.modules["media"])
        return await module.call(PlatformCall(
            callId: "1", call: name, args: args.merging(["player": .string("main")]) { $1 }
        ))
    }

    func testAThreeItemQueuePlaysThroughAsTheHostMovesTheClock() async throws {
        let registry = registry()
        let module = try XCTUnwrap(registry.modules["media"])
        XCTAssertTrue(try registry.configureMedia(for: spec()))
        var events = module.events.makeAsyncIterator()
        XCTAssertEqual(player(registry)["currentItemId"], .string("one"))
        let played = try await call(registry, "media.play")
        XCTAssertEqual(played, .success(.object([:])))
        let clock = PlatformEvent(
            event: "media.statusChanged",
            data: .object(["player": .string("main"), "advanceMs": .number(1500)])
        )
        XCTAssertTrue(module.simulate(clock))
        XCTAssertEqual(player(registry)["currentItemId"], .string("two"))
        XCTAssertEqual(player(registry)["positionMs"], .number(500))
        XCTAssertTrue(module.simulate(clock))
        XCTAssertEqual(player(registry)["currentItemId"], .string("three"))
        XCTAssertEqual(player(registry)["status"], .string("ended"))
        var names: [String] = []
        for _ in 0 ..< 4 {
            await names.append(events.next()?.event ?? "")
        }
        // The runtime delivers the simulated `media.statusChanged` itself; the end comes as its own event.
        XCTAssertEqual(names, ["media.statusChanged", "media.itemChanged", "media.itemChanged", "media.ended"])
    }

    func testQueueCallsAndTheirErrors() async throws {
        let registry = registry()
        try registry.configureMedia(for: spec())
        let missing = try await call(registry, "media.skipTo", ["itemId": .string("nine")])
        XCTAssertEqual(missing, .failure(.invalidArgs, "item_not_found"))
        let skipped = try await call(registry, "media.skipTo", ["itemId": .string("three")])
        XCTAssertEqual(skipped, .success(.object([:])))
        XCTAssertEqual(player(registry)["currentIndex"], .number(2))
        let timer = JSONValue.object(["ms": .number(500)])
        _ = try await call(registry, "media.setSleepTimer", ["timer": timer])
        XCTAssertEqual(player(registry)["sleepRemainingMs"], .number(500))
        _ = try await call(registry, "media.setRate", ["rate": .number(2)])
        XCTAssertEqual(player(registry)["rate"], .number(2))
    }

    func testTheQueueFollowsItsData() throws {
        let registry = registry()
        try registry.configureMedia(for: spec())
        XCTAssertFalse(try registry.configureMedia(for: spec()), "the same data changes nothing")
        let rest = #"[{"id":"two","title":"Two","durationMs":1000,"source":{"sample":"silence"}}]"#
        XCTAssertTrue(try registry.configureMedia(for: spec(rest)))
        XCTAssertEqual(player(registry)["currentItemId"], .string("two"))
        XCTAssertTrue(registry.configureMedia(for: nil))
        XCTAssertEqual(player(registry), [:])
    }

    func testEachPresentationAndPrototypeHasItsOwnPlayers() async throws {
        let base = PrototypePlatformRegistry(modules: [PrototypeFakeMediaModule()])
        let first = base.forPresentation()
        let second = base.forPresentation()
        try first.configureMedia(for: spec())
        try second.configureMedia(for: spec())
        _ = try await call(first, "media.next")
        XCTAssertEqual(player(first)["currentItemId"], .string("two"))
        XCTAssertEqual(player(second)["currentItemId"], .string("one"))
        try first.configureMedia(for: spec(id: "another"))
        XCTAssertEqual(player(first)["currentItemId"], .string("one"))
    }

    func testTheRegistryNamesTheQueueCapabilityAndReportsAFake() {
        let registry = registry()
        XCTAssertTrue(registry.capabilities.contains("prototype_platform_media_v1"))
        XCTAssertTrue(registry.capabilities.contains("prototype_platform_media_queue_v1"))
        XCTAssertEqual(registry.reportMode(for: "media"), .fake)
    }
}

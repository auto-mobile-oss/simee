@testable import AutoMobilePrototypeAgentCore
import XCTest

/// The cast receiver makes no player of the engine's, so this one only counts what the device plays.
@MainActor
private final class CountingEngine: PrototypeVideoEngine {
    var offersPictureInPicture = false
    var hasPictureInPicture = false
    private(set) var made = 0

    func makePlayer(_: any PrototypeVideoPlayerListener) -> any PrototypeVideoPlayer {
        made += 1
        return PrototypeCastReceiverPlayer(length: 10000, now: { 0 })
    }
}

/// The `cast` module's simulated route over the `media` module (#4091).
@MainActor
final class PrototypeCastModuleTests: XCTestCase {
    @MainActor
    private final class Time {
        var ms = 0
    }

    private let time = Time()
    private let engine = CountingEngine()
    private var events: [PlatformEvent] = []

    private func spec() throws -> PrototypeSpec {
        try JSONDecoder().decode(PrototypeSpec.self, from: Data(#"""
        {"id":"tv","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media","cast"]},
         "media":{"players":{"main":{"kind":"video","source":{"url":"https://media.example/a.mp4"}},
           "local":{"kind":"video","source":{"asset":"clip"}}}},
         "root":{"type":"column","children":[{"type":"castButton","player":"main"}]}}
        """#.utf8))
    }

    private struct Shown {
        let driver: PrototypePlatformDriver
        let media: PrototypeMediaModule
        let cast: PrototypeCastModule
        let session: PrototypeSession
    }

    private func shown() throws -> Shown {
        let time = time
        let library = PrototypeMediaLibrary()
        let registry = PrototypePlatformRegistry(modules: [
            PrototypeMediaModule(engine: engine, library: library, interval: nil, clock: { time.ms }),
            PrototypeCastModule(wait: { _ in }),
        ])
        XCTAssertTrue(registry.capabilities.contains("prototype_platform_cast_v1"))
        let driver = PrototypePlatformDriver(registry: registry.forPresentation(), clock: ManualClock())
        var session = PrototypeSession()
        let spec = try spec()
        try session.show(spec)
        driver.onEvent = { [weak self] in self?.events.append($0) }
        driver.registry.configureMedia(for: spec)
        driver.subscribe()
        return try Shown(
            driver: driver,
            media: XCTUnwrap(driver.registry.modules["media"] as? PrototypeMediaModule),
            cast: XCTUnwrap(driver.registry.modules["cast"] as? PrototypeCastModule),
            session: session
        )
    }

    private func drain() async {
        for _ in 0 ..< 200 { await Task.yield() }
    }

    private func simulate(_ shown: Shown, _ event: String, _ data: String) throws -> String? {
        try shown.driver.simulate(id: "tv", event: event, data: decodeJSON(data), session: shown.session)
    }

    private func routes(_ shown: Shown) throws {
        XCTAssertNil(try simulate(shown, "cast.routesChanged", #"{"state":"notConnected","routeCount":1}"#))
    }

    private func player(_ shown: Shown, _ key: String) -> JSONValue? {
        shown.media.state["players"]?.objectFields?["main"]?.objectFields?[key]
    }

    private func call(_ module: any PrototypePlatformModule, _ name: String) async -> PlatformCallResult {
        await module.call(PlatformCall(callId: name, call: name, args: ["player": .string("main")]))
    }

    private var heard: [String] { events.map(\.event).filter { $0.hasPrefix("cast.session") } }

    func testTheSimulatedRouteConnectsPlaysPausesAndDisconnects() async throws {
        let shown = try shown()
        shown.cast.press("main")
        await drain()
        XCTAssertEqual(shown.cast.state["state"], .string("unavailable"))

        try routes(shown)
        shown.cast.press("main")
        await drain()
        XCTAssertEqual(shown.cast.state["state"], .string("connected"))
        XCTAssertEqual(shown.cast.state["protocol"], .string("airplay"))
        XCTAssertEqual(shown.cast.state["deviceName"], .string("Simulated TV"))

        _ = await call(shown.media, "media.play")
        XCTAssertEqual(player(shown, "playing"), .bool(true))
        time.ms += 1200
        shown.media.tick()
        XCTAssertEqual(player(shown, "positionMs"), .number(1200))
        _ = await call(shown.media, "media.pause")
        XCTAssertEqual(player(shown, "playing"), .bool(false))

        _ = await call(shown.cast, "cast.disconnect")
        await drain()
        XCTAssertEqual(shown.cast.state["state"], .string("notConnected"))
        XCTAssertEqual(heard, ["cast.sessionStarting", "cast.sessionStarted", "cast.sessionEnded"])
    }

    func testAPlayerWithNoURLIsNotCastable() async throws {
        let shown = try shown()
        try routes(shown)
        shown.cast.press("local")
        await drain()
        XCTAssertEqual(shown.cast.state["state"], .string("notConnected"))
        XCTAssertEqual(events.last?.data.objectFields?["reason"], .string("media_not_castable"))
    }

    func testAHostDrivesASessionAndOneThatCannotHappenIsRefused() async throws {
        let shown = try shown()
        let session = #""player":"main","protocol":"airplay","deviceName":"Den""#
        XCTAssertNil(try simulate(shown, "cast.sessionStarted", "{\(session),\"positionMs\":1500}"))
        XCTAssertEqual(shown.cast.state["deviceName"], .string("Den"))
        XCTAssertEqual(player(shown, "positionMs"), .number(1500))
        XCTAssertEqual(
            try simulate(shown, "cast.routesChanged", #"{"state":"noDevices","routeCount":0}"#),
            "invalid_args: a session is on: end it with cast.sessionEnded or cast.sessionFailed first"
        )
        XCTAssertEqual(
            try simulate(shown, "cast.sessionEnded", #"{"player":"local","protocol":"airplay","deviceName":"","positionMs":0}"#),
            "invalid_args: there is no session of local to end"
        )
        XCTAssertEqual(shown.cast.state["state"], .string("connected"))
        XCTAssertNil(try simulate(shown, "cast.sessionEnded", "{\(session),\"positionMs\":1500}"))
        XCTAssertEqual(shown.cast.state["state"], .string("notConnected"))
        shown.driver.clearOutcomes()
        XCTAssertEqual(shown.cast.state["state"], .string("unavailable"))
    }
}

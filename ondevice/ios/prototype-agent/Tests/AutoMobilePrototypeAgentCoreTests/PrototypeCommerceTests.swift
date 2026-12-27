@testable import AutoMobilePrototypeAgentCore
import Foundation
import Security
import XCTest

/// The fake store (#4094): the rules over the corpus Kotlin replays, then a driver over a real session.
@MainActor
final class PrototypeCommerceTests: XCTestCase {
    nonisolated private static let mark = "purchase-private-4094"
    private static let hour = 3_600_000
    private static let term = 37 * 24 * hour

    private struct StoreFailure: Error, CustomStringConvertible {
        let description: String
    }

    /// Its error quotes the record, as a careless store's might.
    private final class Store: PrototypeModuleStore {
        var records: [String: String] = [:]
        var broken = false

        func load(id: String) throws -> String? {
            if broken { throw StoreFailure(description: "cannot read \(records[id] ?? "")") }
            return records[id]
        }

        func save(id: String, text: String) throws {
            if broken { throw StoreFailure(description: "cannot store \(text)") }
            records[id] = text
        }

        func delete(id: String) throws -> Bool { records.removeValue(forKey: id) != nil }
    }

    private final class Ids: PrototypeIdGenerator {
        var issued = 0
        func next() -> String {
            issued += 1
            return "\(PrototypeCommerceTests.mark)-\(issued)"
        }
    }

    private final class LogSink { var lines: [String] = [] }

    /// One presentation, wired as `PrototypeModel` wires it.
    @MainActor
    private final class Shown {
        let driver: PrototypePlatformDriver
        var session = PrototypeSession()
        var events: [PrototypeEvent] = []
        private let sink = LogSink()
        var logged: [String] { sink.lines }

        init(_ store: Store, _ clock: SteppedClock) throws {
            let sink = sink
            let registry = PrototypePlatformRegistry(modules: [
                PrototypeCommerceModule(store: store, clock: clock, ids: Ids(), log: { sink.lines.append($0) }),
            ]).forPresentation()
            driver = PrototypePlatformDriver(registry: registry, clock: clock)
            driver.accepts = { [unowned self] in
                session.acceptsPlatformResult($0, $1, durationMs: $2, simulated: $3)
            }
            driver.onState = { [unowned self] in try? session.setPlatformState($0) }
            driver.onComplete = { [unowned self] id, result, duration, simulated in
                events += session.completePlatformCall(id, result, durationMs: duration, simulated: simulated)
                driver.perform(session.takePlatformCommands())
            }
            driver.onEvent = { [unowned self] event in
                events += (try? session.deliverPlatformEvent(
                    event.event, data: event.data, simulated: event.simulated
                )) ?? []
            }
            session.show(try driver.seedForShow(
                PrototypeCommerceTests.spec(), previousLocationBlock: nil, previousSensorsBlock: nil,
                previousSessionID: 0, sessionID: 1
            ) { registry.snapshot })
            driver.subscribe()
        }

        var commerce: PrototypeCommerceModule { driver.registry.modules["commerce"] as! PrototypeCommerceModule }
        var platform: [String: JSONValue]? { session.spec?.platformState["commerce"]?.objectFields }
        var entitlements: JSONValue? { platform?["entitlements"] }
        var last: String? { platform?["lastTransaction"]?.objectFields?["status"]?.stringValue }
        var data: [String: JSONValue] { session.spec?.data ?? [:] }

        func start(_ call: String, _ args: String = "{}", into: String? = "/data/purchase") async throws {
            let target = into.map { #","into":"\#($0)""# } ?? ""
            events += try session.run(decodeActions(
                #"[{"type":"platform","call":"\#(call)","args":\#(args),"statusKey":"buyStatus"\#(target)}]"#
            ))
            let (answered, asked) = (outcomes().count, commerce.offer)
            driver.perform(session.takePlatformCommands())
            await until { self.outcomes().count > answered || self.commerce.offer !== asked }
        }

        func tap(_ product: String, into: String? = "/data/purchase") async throws {
            try await start("commerce.purchase", #"{"productId":{"value":"\#(product)"}}"#, into: into)
        }

        func buy(_ product: String, into: String? = "/data/purchase") async throws {
            try await tap(product, into: into)
            try XCTUnwrap(commerce.offer).confirm()
            await driver.settled()
        }

        func queue(_ outcome: String, _ call: String = "commerce.purchase") throws {
            XCTAssertNil(try driver.queueCallOutcome(
                id: "platform-commerce", call: call, outcome: decodeJSON(outcome), session: session
            ))
        }

        func simulate(_ data: String) throws -> String? {
            try driver.simulate(
                id: "platform-commerce", event: "commerce.entitlementsChanged", data: decodeJSON(data),
                session: session
            )
        }

        /// Calls and events cross tasks: waits for what they bring, up to five seconds.
        func until(_ reached: () -> Bool) async {
            for _ in 0 ..< 5000 where !reached() { try? await Task.sleep(for: .milliseconds(1)) }
        }

        func heard(_ count: Double, line: UInt = #line) async {
            await until { changes == .number(count) }
            // Nothing more follows.
            for _ in 0 ..< 20 { await Task.yield() }
            XCTAssertEqual(changes, .number(count), line: line)
        }

        func outcomes() -> [String] {
            events.filter { $0.name == "prototype_platform" }.compactMap { event in
                let fields = event.payload.objectFields
                return fields?["error"]?.objectFields?["code"]?.stringValue ?? fields?["outcome"]?.stringValue
            }
        }

        /// How many entitlement changes the spec's own handler heard.
        var changes: JSONValue? { session.state["changes"] }

        func close() {
            driver.registry.configureCommerce(for: nil)
            driver.stopEvents()
        }
    }

    private static func fixture(_ path: String) throws -> Data {
        try Data(contentsOf: URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("test/fixtures/\(path)"))
    }

    private static func spec() throws -> PrototypeSpec {
        try JSONDecoder().decode(PrototypeSpec.self, from: fixture("prototype-spec/valid/platform-commerce.json"))
    }

    private func corpus(_ name: String) throws -> [String: JSONValue] {
        try XCTUnwrap(
            JSONDecoder().decode(JSONValue.self, from: Self.fixture("prototype-store/\(name).json")).objectFields
        )
    }

    private func list(_ value: JSONValue?) throws -> [[String: JSONValue]] {
        guard case let .array(items)? = value else { return try XCTUnwrap(nil) }
        XCTAssertFalse(items.isEmpty)
        return items.compactMap(\.objectFields)
    }

    private func integer(_ value: JSONValue?) throws -> Int {
        guard case let .number(number)? = value else { return try XCTUnwrap(nil) }
        return Int(number)
    }

    private func held(_ ids: String..., status: String = "active") -> JSONValue {
        .object(Dictionary(uniqueKeysWithValues: ids.map { ($0, .string(status)) }))
    }

    private func fields(_ step: PrototypeStoreSession.Step) throws -> [String: JSONValue] {
        var fields = try ["stored": decodeJSON(step.session.stored())]
        fields["result"] = step.result
        fields["event"] = step.event
        fields["error"] = step.failure.map {
            .object(["code": .string($0.code.rawValue), "message": .string($0.message)])
        }
        return fields
    }

    func testThePurchaseCorpus() throws {
        let json = try corpus("purchases")
        let catalog = try PrototypeStoreSession.Catalog(block: XCTUnwrap(json["commerce"]))
        for run in try list(json["runs"]) {
            var session = PrototypeStoreSession()
            for step in try list(run["steps"]) {
                let name = "\(run["name"]?.stringValue ?? ""): \(step["name"]?.stringValue ?? "")"
                let actual: [String: JSONValue]
                switch step["op"]?.stringValue {
                case "buy":
                    let outcome = try XCTUnwrap(step["outcome"]?.objectFields)
                    let answer = try outcome["error"]?.objectFields.map {
                        PrototypeStoreSession.failed($0["code"]?.stringValue ?? "", $0["message"]?.stringValue ?? "")
                    } ?? PrototypeStoreSession.outcome(
                        outcome["result"], newId: XCTUnwrap(step["newId"]?.stringValue)
                    )
                    let bought = try session.buy(
                        XCTUnwrap(step["productId"]?.stringValue), catalog, answer, nowMs: integer(step["nowMs"])
                    )
                    session = bought.session
                    actual = try fields(bought)
                case "simulate":
                    let changed = try session.simulate(
                        XCTUnwrap(step["data"]), catalog, nowMs: integer(step["nowMs"])
                    )
                    session = changed.session
                    actual = try fields(changed)
                case "expire":
                    let ended = try session.expired(nowMs: integer(step["nowMs"]))
                    session = ended.session
                    actual = try ["stored": decodeJSON(session.stored()), "events": .array(ended.events)]
                default:
                    session = try session.sooner(by: integer(step["ms"]))
                    actual = try ["stored": decodeJSON(session.stored())]
                }
                let expected = step.filter { ["stored", "result", "event", "events", "error"].contains($0.key) }
                XCTAssertEqual(actual, expected, name)
            }
        }
    }

    func testTheRestoreCorpus() throws {
        let json = try corpus("restore")
        let catalog = try PrototypeStoreSession.Catalog(block: XCTUnwrap(json["commerce"]))
        for item in try list(json["cases"]) {
            let name = item["name"]?.stringValue ?? ""
            guard let parsed = PrototypeStoreSession.parse(item["stored"]?.stringValue) else {
                XCTAssertNil(item["restored"], name)
                continue
            }
            let (session, events) = try parsed.listed(in: catalog).expired(nowMs: integer(item["nowMs"]))
            XCTAssertEqual(try decodeJSON(session.stored()), item["restored"], name)
            XCTAssertEqual(.array(events), item["events"], name)
        }
    }

    func testTheSheetsPriceLine() throws {
        for item in try list(corpus("terms")["cases"]) {
            let product = try XCTUnwrap(PrototypeStoreSession.Item(XCTUnwrap(item["product"])))
            XCTAssertEqual(product.terms, item["terms"]?.stringValue)
        }
    }

    func testConfirmingBuysAndARelaunchRestoresItUntilItsEnd() async throws {
        let store = Store()
        let clock = SteppedClock()
        let shown = try Shown(store, clock)
        XCTAssertEqual(shown.entitlements, held())
        XCTAssertEqual(shown.platform?["lastTransaction"], .null)
        try await shown.tap("pro_monthly")
        XCTAssertEqual(shown.commerce.offer?.item.title, "Pro")
        XCTAssertEqual(shown.commerce.offer?.item.terms, "7 days free, then 4.99 USD per month")
        // It waits for the user, past the default deadline of other calls.
        clock.advance(600_000)
        shown.commerce.offer?.confirm()
        await shown.driver.settled()
        XCTAssertNil(shown.commerce.offer)
        XCTAssertEqual(shown.entitlements, held("pro_monthly"))
        XCTAssertEqual(
            shown.data["purchase"],
            try decodeJSON(#"{"status":"purchased","transactionId":"txn-\#(Self.mark)-1"}"#)
        )
        await shown.heard(1)
        // What is owned is refused before any sheet opens.
        try await shown.tap("pro_monthly")
        XCTAssertNil(shown.commerce.offer)
        XCTAssertEqual(shown.outcomes(), ["success", "platform_error"])
        shown.close()

        let again = try Shown(store, clock)
        XCTAssertEqual(again.entitlements, held("pro_monthly"))
        try await again.start("commerce.restore", into: "/data/restored")
        XCTAssertEqual(
            again.data["restored"], try decodeJSON(#"{"entitlements":{"pro_monthly":"active"}}"#)
        )
        await again.heard(0)
        clock.advance(Self.term - 1)
        XCTAssertEqual(again.entitlements, held("pro_monthly"))
        clock.advance(1)
        await again.heard(1)
        XCTAssertEqual(again.entitlements, held())
    }

    func testTheHostsClockEndsASubscriptionSoonerEvenAfterARelaunch() async throws {
        let store = Store()
        let clock = SteppedClock()
        let shown = try Shown(store, clock)
        try await shown.buy("pro_monthly")
        shown.commerce.advance(by: Self.hour)
        shown.close()
        clock.advance(Self.term - Self.hour)
        for changes in [1.0, 0] {
            let again = try Shown(store, clock)
            XCTAssertEqual(again.entitlements, held())
            await again.heard(changes)
            again.close()
        }
        let third = try Shown(store, clock)
        try await third.buy("pro_monthly")
        third.commerce.advance(by: Self.term)
        await third.heard(2)
        XCTAssertEqual(third.entitlements, held())
    }

    func testCancellingBuysNothing() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        try await shown.tap("no_ads")
        try await shown.tap("pro_monthly", into: "/data/other")
        shown.commerce.offer?.cancel()
        await shown.driver.settled()
        XCTAssertEqual(shown.outcomes(), ["too_many_in_flight", "cancelled"])
        XCTAssertEqual(shown.entitlements, held())
        XCTAssertTrue(store.records.isEmpty)
    }

    /// The session cancels a call when another writes to the same `into`.
    func testAPurchaseIntoTheSamePlaceReplacesTheOpenSheet() async throws {
        let shown = try Shown(Store(), SteppedClock())
        try await shown.tap("no_ads")
        try await shown.tap("pro_monthly")
        XCTAssertEqual(shown.outcomes(), ["cancelled"])
        XCTAssertEqual(shown.commerce.offer?.item.id, "pro_monthly")
        shown.commerce.offer?.confirm()
        await shown.driver.settled()
        XCTAssertEqual(shown.outcomes(), ["cancelled", "success"])
        XCTAssertEqual(shown.entitlements, held("pro_monthly"))
        XCTAssertNil(shown.commerce.offer)
    }

    func testQueuedOutcomesPassTheSheetAndAPendingOneIsSettledLater() async throws {
        let shown = try Shown(Store(), SteppedClock())
        for outcome in [
            #"{"result":{"status":"pending","transactionId":"p1"}}"#,
            #"{"error":{"code":"platform_error","message":"Card declined"}}"#,
            #"{"error":{"code":"unavailable"}}"#, #"{"error":{"code":"cancelled"}}"#,
            #"{"result":{"status":"bought"}}"#, #"{"result":{"status":"purchased"}}"#,
        ] { try shown.queue(outcome) }
        for _ in 0 ..< 5 { try await shown.tap("no_ads") }
        XCTAssertEqual(shown.last, "pending")
        XCTAssertEqual(shown.entitlements, held())
        XCTAssertNil(try shown.simulate(#"{"transactionId":"p1","resolution":"approved"}"#))
        XCTAssertEqual(shown.entitlements, held("no_ads"))
        try await shown.tap("pro_monthly")
        XCTAssertEqual(shown.entitlements, held("no_ads", "pro_monthly"))
        XCTAssertEqual(
            shown.outcomes(),
            ["success", "platform_error", "platform_error", "cancelled", "platform_error", "success"]
        )
        try shown.queue(#"{"error":{"code":"unavailable","message":"offline"}}"#, "commerce.restore")
        try shown.queue(#"{"result":{}}"#, "commerce.restore")
        for _ in 0 ..< 2 { try await shown.start("commerce.restore") }
        XCTAssertEqual(Array(shown.outcomes().suffix(2)), ["platform_error", "success"])
    }

    func testOnlyARealChangeIsAnEvent() async throws {
        let shown = try Shown(Store(), SteppedClock())
        XCTAssertTrue(
            try shown.simulate(#"{"productId":"pro_monthly","change":"renew"}"#)?.contains("is not held") == true
        )
        XCTAssertTrue(try shown.simulate("{}")?.hasPrefix("invalid_args:") == true)
        try await shown.buy("pro_monthly")
        XCTAssertNil(try shown.simulate(#"{"productId":"pro_monthly","change":"renew"}"#))
        await shown.heard(1)
        XCTAssertNil(try shown.simulate(#"{"productId":"pro_monthly","change":"gracePeriod"}"#))
        XCTAssertEqual(shown.entitlements, held("pro_monthly", status: "gracePeriod"))
        XCTAssertNil(try shown.simulate(#"{"productId":"pro_monthly","change":"expire"}"#))
        XCTAssertEqual(shown.entitlements, held())
        await shown.heard(3)
    }

    func testARefusedWriteOrStoreSellsNothing() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        try await shown.buy("no_ads", into: "/data/purchase/missing/deep")
        XCTAssertTrue(store.records.isEmpty)
        store.broken = true
        try await shown.buy("no_ads")
        try await shown.start("commerce.restore")
        XCTAssertEqual(shown.outcomes(), ["platform_error", "platform_error", "platform_error"])
        XCTAssertEqual(shown.entitlements, held())
        await shown.heard(0)
        // The store's own words, which quote the record, stop at the module.
        XCTAssertEqual(shown.logged.count, 2)
        XCTAssertFalse((shown.logged.joined() + String(describing: shown.events)).contains(Self.mark))
    }

    func testAPurchaseNeedsNoInto() async throws {
        let shown = try Shown(Store(), SteppedClock())
        let before = shown.data
        try await shown.buy("coins_100", into: nil)
        XCTAssertEqual(shown.outcomes(), ["success"])
        XCTAssertEqual(shown.data, before)
        XCTAssertEqual(shown.last, "purchased")
        XCTAssertEqual(shown.entitlements, held())
        await shown.heard(0)
    }

    func testClearingTheStorageEmptiesOnlyThatPrototype() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        try await shown.buy("no_ads")
        store.records["other"] = "x"
        XCTAssertEqual(try shown.commerce.clear(id: "other"), 1)
        XCTAssertEqual(shown.commerce.state["entitlements"], held("no_ads"))
        XCTAssertEqual(try shown.commerce.clear(id: "platform-commerce"), 1)
        XCTAssertEqual(shown.commerce.state["entitlements"], held())
        XCTAssertEqual(try shown.commerce.clear(id: "platform-commerce"), 0)
    }

    func testAnAppWithoutAKeychainRefusesCommerceByName() throws {
        let without = PrototypePlatformRegistry()
        XCTAssertFalse(without.capabilities.contains("prototype_platform_commerce_v1"))
        XCTAssertTrue(try without.keychainRefusal(for: Self.spec())?.hasPrefix("The commerce") == true)
        let with = PrototypePlatformRegistry(modules: [PrototypeCommerceModule(store: Store())])
        XCTAssertTrue(with.capabilities.contains("prototype_platform_commerce_v1"))
        XCTAssertNil(try with.keychainRefusal(for: Self.spec()))
        XCTAssertEqual(with.reportMode(for: "commerce"), .fake)
        XCTAssertEqual(PrototypeHostLayer(hitRectKey: "modal.purchase"), .top)
    }
}

@testable import AutoMobilePrototypeAgentCore
import Foundation
import Security
import XCTest

/// The fake identity provider (#4094): the rules over the corpus Kotlin replays, then a driver over a
/// real session.
@MainActor
final class PrototypeAuthTests: XCTestCase {
    nonisolated private static let secret = "token-private-4094"

    private struct StoreFailure: Error, CustomStringConvertible {
        let description: String
    }

    /// Its error quotes the session, as a careless store's might.
    private final class Store: PrototypeAuthSessionStore {
        var sessions: [String: String] = [:]
        var broken = false
        var last = ""

        func load(id: String) throws -> String? { sessions[id] }

        func save(id: String, session: String) throws {
            last = session
            if broken { throw StoreFailure(description: "cannot store \(session)") }
            sessions[id] = session
        }

        func delete(id: String) throws -> Bool {
            if broken { throw StoreFailure(description: "cannot delete \(sessions[id] ?? "")") }
            return sessions.removeValue(forKey: id) != nil
        }
    }

    private struct Ids: PrototypeIdGenerator {
        func next() -> String { PrototypeAuthTests.secret }
    }

    /// Wall time and timers that only `advance` moves.
    private final class SteppedClock: PrototypeClock {
        final class Timer: PrototypeTimerHandle {
            let at: Int
            var fire: (() -> Void)?
            init(at: Int, _ fire: @escaping () -> Void) {
                self.at = at
                self.fire = fire
            }

            func cancel() { fire = nil }
        }

        private(set) var nowMilliseconds = 0
        private var timers: [Timer] = []

        func schedule(afterMilliseconds delay: Int, _ fire: @escaping () -> Void) -> any PrototypeTimerHandle {
            let timer = Timer(at: nowMilliseconds + delay, fire)
            timers.append(timer)
            return timer
        }

        func advance(_ milliseconds: Int) {
            let end = nowMilliseconds + milliseconds
            while let next = timers.filter({ $0.fire != nil && $0.at <= end }).min(by: { $0.at < $1.at }) {
                nowMilliseconds = max(nowMilliseconds, next.at)
                let fire = next.fire
                next.fire = nil
                fire?()
            }
            nowMilliseconds = end
            timers.removeAll { $0.fire == nil }
        }
    }

    /// One presentation, wired as `PrototypeModel` wires it.
    @MainActor
    private final class Shown {
        let driver: PrototypePlatformDriver
        let clock: SteppedClock
        var session = PrototypeSession()
        var events: [PrototypeEvent] = []

        init(_ store: Store, _ clock: SteppedClock) throws {
            self.clock = clock
            let sink = LogSink()
            let registry = PrototypePlatformRegistry(
                modules: [PrototypeAuthModule(store: store, clock: clock, ids: Ids(), log: { sink.lines.append($0) })]
            ).forPresentation()
            driver = PrototypePlatformDriver(registry: registry, clock: clock)
            self.sink = sink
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
            let spec = try PrototypeAuthTests.spec()
            session.show(try driver.seedForShow(
                spec, previousLocationBlock: nil, previousSensorsBlock: nil, previousSessionID: 0, sessionID: 1
            ) { registry.snapshot })
            driver.subscribe()
        }

        final class LogSink { var lines: [String] = [] }
        private let sink: LogSink
        var logged: [String] { sink.lines }

        var auth: PrototypeAuthModule { driver.registry.modules["auth"] as! PrototypeAuthModule }
        var platform: JSONValue? { session.spec?.platformState["auth"] }
        var data: [String: JSONValue] { session.spec?.data ?? [:] }

        func start(_ call: String, into: String? = nil) async throws {
            let target = into.map { #","into":"\#($0)""# } ?? ""
            events += try session.run(decodeActions(
                #"[{"type":"platform","call":"\#(call)","args":{},"statusKey":"signInStatus"\#(target)}]"#
            ))
            driver.perform(session.takePlatformCommands())
            for _ in 0 ..< 20 { await Task.yield() }
        }

        func call(_ call: String, into: String? = nil) async throws {
            try await start(call, into: into)
            await driver.settled()
        }

        func signIn(_ account: String, into: String? = nil) async throws {
            try await start("auth.signIn", into: into)
            try XCTUnwrap(auth.chooser).choose(account)
            await driver.settled()
        }

        func outcomes() -> [String] {
            events.filter { $0.name == "prototype_platform" }.compactMap { event in
                let fields = event.payload.objectFields
                return fields?["error"]?.objectFields?["code"]?.stringValue ?? fields?["outcome"]?.stringValue
            }
        }

        func close() {
            driver.registry.configureAuth(for: nil)
            driver.stopEvents()
        }

        /// Everything a host, a log or a spec could read.
        func visible() throws -> String {
            let report = driver.registry.report(runtime: .iosAgent, inFlight: [:])
            return [
                String(describing: events), logged.joined(), String(reflecting: session),
                String(describing: driver.registry.snapshot), String(reflecting: auth), String(describing: report),
            ].joined(separator: "\n")
        }
    }

    private static func fixture(_ path: String) throws -> Data {
        try Data(contentsOf: URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("test/fixtures/\(path)"))
    }

    private static func spec() throws -> PrototypeSpec {
        try JSONDecoder().decode(PrototypeSpec.self, from: fixture("prototype-spec/valid/platform-auth.json"))
    }

    private func corpus(_ name: String) throws -> (PrototypeAuthSession.Provider, [[String: JSONValue]]) {
        let fields = try XCTUnwrap(
            JSONDecoder().decode(JSONValue.self, from: Self.fixture("prototype-auth/\(name).json")).objectFields
        )
        guard case let .array(cases)? = fields["cases"] else { return try XCTUnwrap(nil) }
        XCTAssertFalse(cases.isEmpty)
        return try (.init(block: XCTUnwrap(fields["auth"])), cases.compactMap(\.objectFields))
    }

    private func milliseconds(_ value: JSONValue?) throws -> Int {
        guard case let .number(number)? = value else { return try XCTUnwrap(nil) }
        return Int(number)
    }

    private let signedOut = JSONValue.object(["signedIn": .bool(false)])

    private func signedIn(_ userId: String) -> JSONValue {
        .object(["signedIn": .bool(true), "userId": .string(userId)])
    }

    func testTheSignInCorpus() throws {
        let (provider, cases) = try corpus("sign-in")
        for item in cases {
            let name = item["name"]?.stringValue ?? ""
            let outcome = try XCTUnwrap(item["outcome"]?.objectFields)
            let answer: PrototypeAuthSession.SignIn
            if let error = outcome["error"]?.objectFields {
                let code = try XCTUnwrap(PlatformErrorCode(rawValue: XCTUnwrap(error["code"]?.stringValue)))
                answer = .refused(PrototypeAuthSession.failureCode(code), error["message"]?.stringValue ?? "")
            } else {
                answer = try PrototypeAuthSession.signIn(
                    outcome["result"], provider: provider, tokenId: XCTUnwrap(item["tokenId"]?.stringValue),
                    nowMs: milliseconds(item["nowMs"])
                )
            }
            switch answer {
            case let .refused(code, message):
                XCTAssertEqual(
                    .object(["code": .string(code.rawValue), "message": .string(message)]), item["error"], name
                )
            case let .accepted(session, result):
                XCTAssertNil(item["error"], name)
                XCTAssertEqual(try decodeJSON(session.stored()), item["session"], name)
                XCTAssertEqual(result, item["result"], name)
                XCTAssertEqual(.object(PrototypeAuthSession.platformState(session)), item["platform"], name)
            }
        }
    }

    func testTheRestoreCorpus() throws {
        let (provider, cases) = try corpus("restore")
        XCTAssertEqual(provider.ttlMs, 3_600_000)
        for item in cases {
            let name = item["name"]?.stringValue ?? ""
            let stored = item["stored"]?.stringValue
            let restored = try PrototypeAuthSession.restore(
                stored, provider: provider, nowMs: milliseconds(item["nowMs"])
            )
            let shown = switch restored {
            case .none: "none"
            case .expired: "expired"
            case .dropped: "dropped"
            case .session: "session"
            }
            XCTAssertEqual(shown, item["restored"]?.stringValue, name)
        }
    }

    func testThePickedAccountSignsInAndARelaunchRestoresIt() async throws {
        let store = Store()
        let clock = SteppedClock()
        let shown = try Shown(store, clock)
        XCTAssertEqual(shown.platform, signedOut)
        try await shown.start("auth.signIn")
        XCTAssertEqual(shown.auth.chooser?.accounts.map(\.id), ["u1", "u2"])
        // It waits for the user, past the default deadline of other calls.
        clock.advance(600_000)
        shown.auth.chooser?.choose("u2")
        await shown.driver.settled()
        XCTAssertNil(shown.auth.chooser)
        XCTAssertEqual(shown.platform, signedIn("u2"))
        XCTAssertEqual(
            shown.data["session"],
            try decodeJSON(#"{"userId":"u2","name":"Grace Hopper","email":"grace@example.com"}"#)
        )
        XCTAssertEqual(shown.outcomes(), ["success"])
        shown.close()

        let again = try Shown(store, clock)
        XCTAssertEqual(again.platform, signedIn("u2"))
        // /data is not restored: a spec that wants it lists it in storage.keys.
        XCTAssertEqual(again.data["session"], .object([:]))
        clock.advance(3_600_000)
        for _ in 0 ..< 20 { await Task.yield() }
        XCTAssertEqual(again.platform, signedOut)
        XCTAssertEqual(again.session.state["expired"], .bool(true))
        XCTAssertTrue(store.sessions.isEmpty)
    }

    func testASessionThatEndedWhileAwayIsReportedOnceAtTheNextLaunch() async throws {
        let store = Store()
        let clock = SteppedClock()
        let shown = try Shown(store, clock)
        try await shown.signIn("u1")
        shown.close()
        clock.advance(3_600_000)
        for expired in [true, false] {
            let again = try Shown(store, clock)
            for _ in 0 ..< 20 { await Task.yield() }
            XCTAssertEqual(again.platform, signedOut)
            XCTAssertEqual(again.session.state["expired"], .bool(expired))
            again.close()
        }
    }

    func testCancellingKeepsTheSessionThereWas() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        try await shown.signIn("u1")
        try await shown.start("auth.signIn")
        try await shown.start("auth.signIn")
        XCTAssertEqual(shown.outcomes(), ["success", "too_many_in_flight"])
        shown.auth.chooser?.cancel()
        await shown.driver.settled()
        XCTAssertEqual(shown.outcomes().last, "cancelled")
        XCTAssertEqual(shown.platform, signedIn("u1"))
        XCTAssertEqual(store.sessions.count, 1)
    }

    func testASecondSignInIntoTheSamePlaceTakesTheSheetOver() async throws {
        let shown = try Shown(Store(), SteppedClock())
        try await shown.start("auth.signIn", into: "/data/session")
        let first = try XCTUnwrap(shown.auth.chooser)
        try await shown.start("auth.signIn", into: "/data/session")
        let second = try XCTUnwrap(shown.auth.chooser)
        XCTAssertFalse(first === second)
        try second.choose(XCTUnwrap(second.accounts.first).id)
        await shown.driver.settled()
        XCTAssertEqual(shown.outcomes(), ["cancelled", "success"])
    }

    func testSigningOutRemovesTheSessionAndWhatTheSignInWrote() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        try await shown.signIn("u1", into: "/data/who")
        XCTAssertNotNil(shown.data["who"])
        try await shown.call("auth.signOut", into: "/data/who")
        XCTAssertNil(shown.data["who"])
        XCTAssertEqual(shown.platform, signedOut)
        XCTAssertTrue(store.sessions.isEmpty)
        // Nothing to remove is no failure.
        try await shown.call("auth.signOut", into: "/data/who")
        XCTAssertEqual(shown.outcomes(), ["success", "success", "success"])
    }

    func testQueuedOutcomesSignInForRealOrFail() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        for outcome in [
            #"{"result":{"userId":"u2"}}"#, #"{"result":{"userId":"u9"}}"#,
            #"{"error":{"code":"unavailable","message":"offline"}}"#, #"{"error":{"code":"timeout"}}"#,
        ] {
            XCTAssertNil(try shown.driver.queueCallOutcome(
                id: "platform-auth", call: "auth.signIn", outcome: decodeJSON(outcome), session: shown.session
            ))
        }
        for _ in 0 ..< 4 { try await shown.call("auth.signIn") }
        XCTAssertEqual(shown.outcomes(), ["success", "platform_error", "unavailable", "platform_error"])
        XCTAssertEqual(shown.platform, signedIn("u2"))
        XCTAssertEqual(store.sessions.count, 1)
    }

    func testTheHostCanEndASessionAndOnlyOneThereIs() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        func simulate(_ data: String) throws -> String? {
            try shown.driver.simulate(
                id: "platform-auth", event: "auth.sessionExpired", data: decodeJSON(data), session: shown.session
            )
        }
        XCTAssertTrue(try simulate("{}")?.hasPrefix("invalid_args: nobody is signed in") == true)
        try await shown.signIn("u1")
        XCTAssertTrue(try simulate(#"{"at":1}"#)?.hasPrefix("invalid_args:") == true)
        XCTAssertNil(try simulate("{}"))
        XCTAssertEqual(shown.platform, signedOut)
        XCTAssertEqual(shown.session.state["expired"], .bool(true))
        XCTAssertTrue(store.sessions.isEmpty)
    }

    func testARefusedWriteOrStoreSignsNobodyIn() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        try await shown.signIn("u1", into: "/data/session/missing/deep")
        XCTAssertEqual(shown.outcomes(), ["platform_error"])
        XCTAssertEqual(shown.platform, signedOut)
        XCTAssertTrue(store.sessions.isEmpty)
        store.broken = true
        try await shown.signIn("u1")
        XCTAssertEqual(shown.outcomes().last, "platform_error")
        XCTAssertEqual(shown.platform, signedOut)
        XCTAssertEqual(shown.data["session"], .object([:]))
    }

    func testClearingTheStorageSignsOutOnlyThatPrototype() async throws {
        let store = Store()
        let shown = try Shown(store, SteppedClock())
        try await shown.signIn("u1")
        store.sessions["other"] = "x"
        XCTAssertEqual(try shown.auth.clear(id: "other"), 1)
        XCTAssertEqual(.object(shown.auth.state), signedIn("u1"))
        XCTAssertEqual(try shown.auth.clear(id: "platform-auth"), 1)
        XCTAssertEqual(.object(shown.auth.state), signedOut)
        XCTAssertEqual(try shown.auth.clear(id: "platform-auth"), 0)
    }

    func testTheTokenIsInTheStoreAndNowhereElse() async throws {
        let store = Store()
        let clock = SteppedClock()
        let shown = try Shown(store, clock)
        try await shown.signIn("u1")
        XCTAssertTrue(store.last.contains(Self.secret))
        store.broken = true
        try await shown.signIn("u2")
        try await shown.call("auth.signOut")
        XCTAssertEqual(shown.outcomes(), ["success", "platform_error", "platform_error"])
        XCTAssertNil(try shown.driver.simulate(
            id: "platform-auth", event: "auth.sessionExpired", data: .object([:]), session: shown.session
        ))
        // The sign-in, the sign-out and the expiry each met a store that quotes the token.
        XCTAssertEqual(shown.logged.count, 3)
        XCTAssertFalse(try shown.visible().contains(Self.secret))
        shown.close()
        store.broken = false
        let again = try Shown(store, clock)
        XCTAssertEqual(again.platform, signedIn("u1"))
        XCTAssertFalse(try again.visible().contains(Self.secret))
        let session = PrototypeAuthSession.Session(token: Self.secret, userId: "u1", expiresAtMs: 1)
        var dumped = ""
        dump(session, to: &dumped)
        XCTAssertFalse((dumped + "\(session)" + String(reflecting: session)).contains(Self.secret))
    }

    private struct Keychain: KeychainClient {
        let status: OSStatus
        func add(_: [String: Any]) -> OSStatus { status }
        func update(_: [String: Any], attributes _: [String: Any]) -> OSStatus { status }
        func copyMatching(_: [String: Any]) -> (OSStatus, Any?) { (status, nil) }
        func delete(_: [String: Any]) -> OSStatus { status }
    }

    func testAnAppWithoutAKeychainRefusesAuthByName() throws {
        XCTAssertNil(KeychainPrototypeSecureValueStore.authSessions(client: Keychain(status: errSecMissingEntitlement)))
        for status in [errSecSuccess, errSecItemNotFound, errSecInteractionNotAllowed] {
            XCTAssertNotNil(KeychainPrototypeSecureValueStore.authSessions(client: Keychain(status: status)))
        }
        let without = PrototypePlatformRegistry()
        XCTAssertFalse(without.capabilities.contains("prototype_platform_auth_v1"))
        XCTAssertTrue(try without.authRefusal(for: Self.spec())?.contains("Keychain") == true)
        let with = PrototypePlatformRegistry(modules: [PrototypeAuthModule(store: Store())])
        XCTAssertTrue(with.capabilities.contains("prototype_platform_auth_v1"))
        XCTAssertNil(try with.authRefusal(for: Self.spec()))
        XCTAssertEqual(with.reportMode(for: "auth"), .fake)
    }

    func testAnOpenChooserCoversThePage() throws {
        var session = PrototypeSession()
        session.show(try Self.spec())
        XCTAssertFalse(PrototypeHostAccessibility(session: session, windowShown: true).pageElementsHidden)
        let open = PrototypeHostAccessibility(session: session, windowShown: true, signInOpen: true)
        XCTAssertTrue(open.pageElementsHidden && open.topIsModal && open.coversApp)
        XCTAssertEqual(PrototypeHostLayer(hitRectKey: "modal.signIn"), .top)
    }
}

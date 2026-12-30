@testable import AutoMobilePrototypeAgentCore
import XCTest

@MainActor
final class PrototypeNotificationEventsTests: XCTestCase {
    private final class Client: NotificationCenterClient {
        var onResponse: ((PrototypeNotificationResponse) -> Void)?
        var onChange: (() -> Void)?
        var categories: [String: [PrototypeNotificationAction]] = [:]
        var requests: [PrototypeNotificationRequest] = []

        func snapshot() async -> PrototypeNotificationSnapshot { .init(authorization: .granted) }
        func add(_ request: PrototypeNotificationRequest) async throws { requests.append(request) }
        var advanced: [String] = []
        var refusesAdvance = false
        func advance(prototypeId: String, by milliseconds: Int) async throws {
            if refusesAdvance { throw CocoaError(.featureUnsupported) }
            advanced.append("\(prototypeId) \(milliseconds) after \(requests.count)")
        }

        func remove(delivered _: [String], pending _: [String]) {}
        func setBadge(_: Int) async throws {}
        func setCategory(_ identifier: String, actions: [PrototypeNotificationAction]) async {
            categories[identifier] = actions
        }
    }

    private let client = Client()

    private func module() -> PrototypeNotificationsModule {
        let module = PrototypeNotificationsModule(client: client)
        module.configure(prototypeId: "viewer", block: .object([
            "channels": .array([.object(["id": .string("news"), "importance": .string("default")])]),
        ]))
        return module
    }

    func testADismissalAndAFiredScheduleReachTheirHandlers() async throws {
        let module = module()
        var events = module.events.makeAsyncIterator()
        let data = JSONValue.object(["story": .number(7)])
        for (occurrence, name) in [
            (PrototypeNotificationOccurrence.dismissed, "dismissed"), (.scheduledFired, "scheduledFired"),
            (.response, "opened"),
        ] {
            client.onResponse?(PrototypeNotificationResponse(
                prototypeId: "viewer", notificationId: "n", actionId: nil, reply: nil, data: data,
                occurrence: occurrence
            ))
            var event = await events.next()
            if event == .stateRefresh("notifications") { event = await events.next() }
            XCTAssertEqual(event, PlatformEvent(event: "notifications.\(name)", data: .object([
                "notificationId": .string("n"), "data": data,
            ])))
            // The driver drops an event the contract does not name.
            XCTAssertEqual(PrototypePlatformValidator.modules["notifications"]?.events.contains(name), true)
        }
        module.stop()
    }

    func testAClockStepMovesTheShownPrototypesNotificationsAfterTheCallsBeforeIt() async {
        let module = module()
        async let scheduled = module.call(PlatformCall(callId: "c", call: "notifications.schedule", args: [
            "id": .string("n"), "channel": .string("news"), "title": .string("Hello"), "delaySeconds": .number(90),
        ]))
        _ = await scheduled
        let moved = await module.advance(by: 60000)
        XCTAssertNil(moved)
        XCTAssertEqual(client.advanced, ["viewer 60000 after 1"])

        client.refusesAdvance = true
        let refused = await module.advance(by: 1)
        XCTAssertNotNil(refused)
        module.stop()
        let stopped = await module.advance(by: 1)
        XCTAssertNil(stopped)
    }

    private func traces() throws -> [[String: JSONValue]] {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0 ..< 5 { root.deleteLastPathComponent() }
        let file = root.appendingPathComponent("test/fixtures/prototype-spec/push/traces.json")
        guard case let .array(traces) = try JSONDecoder().decode(JSONValue.self, from: Data(contentsOf: file))
        else { return [] }
        return traces.compactMap(\.objectFields)
    }

    private func shown(_ spec: JSONValue) throws -> (PrototypePlatformDriver, PrototypeSession) {
        let registry = PrototypePlatformRegistry(modules: [PrototypeNotificationsModule(client: client)])
        let spec = try JSONDecoder().decode(PrototypeSpec.self, from: JSONEncoder().encode(spec))
        registry.configureNotifications(for: spec)
        var session = PrototypeSession()
        _ = session.show(spec)
        return (PrototypePlatformDriver(registry: registry, clock: ManualClock()), session)
    }

    func testAPushRunsTheHandlerOrPostsItsAlertAsTheSharedTracesSay() async throws {
        let traces = try traces()
        XCTAssertFalse(traces.isEmpty)
        for trace in traces {
            let name = trace["name"]?.stringValue ?? ""
            client.requests = []
            var (driver, session) = try shown(XCTUnwrap(trace["spec"]))
            guard case let .array(steps)? = trace["steps"] else { return XCTFail(name) }
            for step in steps {
                let push = try XCTUnwrap(step.objectFields?["push"])
                let expect = try XCTUnwrap(step.objectFields?["expect"]?.objectFields)
                var delivered: [PlatformEvent] = []
                driver.onEvent = { delivered.append($0) }
                let id = try XCTUnwrap(session.spec?.id)
                let outcome = try await driver.push(id: id, push: push, appState: "active", session: session).get()
                let event = try XCTUnwrap(delivered.first)
                let events = try session.deliverPlatformEvent(
                    event.event, data: event.data, simulated: event.simulated, reported: event.reported
                )
                XCTAssertEqual(session.data, expect["data"]?.objectFields, name)
                XCTAssertEqual(session.state, expect["state"]?.objectFields, name)
                guard case let .array(wanted)? = expect["events"] else { return XCTFail(name) }
                let told: [JSONValue?] = events.filter { $0.name == "prototype_platform_event" }.map(\.payload)
                let payloads: [JSONValue?] = wanted.map { $0.objectFields?["payload"] }
                XCTAssertEqual(told, payloads, name)
                let alert = outcome.alert == nil ? nil : push.objectFields?["notification"]?.objectFields
                let titles: [String] = [alert?["title"]?.stringValue].compactMap(\.self)
                XCTAssertEqual(client.requests.map(\.title), titles, name)
                if alert != nil { XCTAssertEqual(client.requests.first?.data, push.objectFields?["data"], name) }
            }
        }
    }

    func testAPushThatCantBeDeliveredChangesNothing() async throws {
        let spec = try XCTUnwrap(traces().first { $0["name"]?.stringValue?.contains("unhandled") == true }?["spec"])
        let (driver, session) = try shown(spec)
        var delivered: [PlatformEvent] = []
        driver.onEvent = { delivered.append($0) }
        for (id, push, want) in [
            ("other", #"{"type":"m"}"#, "Unknown or inactive"),
            ("np-alert", #"{"data":{}}"#, "with a type"),
            ("np-alert", #"{"type":"m","notification":{"title":"x","channel":"nope"}}"#, "declared notification channel"),
        ] {
            let result = try await driver.push(id: id, push: decodeJSON(push), appState: "active", session: session)
            guard case let .failure(refusal) = result else { XCTFail(want); continue }
            XCTAssertTrue(refusal.message.contains(want), refusal.message)
        }
        XCTAssertTrue(delivered.isEmpty)
        let silent = try await driver.push(
            id: "np-alert", push: decodeJSON(#"{"type":"m"}"#), appState: "background", session: session
        ).get()
        XCTAssertEqual(silent.event.objectFields?["data"]?.objectFields?["delivery"], .string("background"))
        XCTAssertTrue(client.requests.isEmpty)
    }

    func testANotificationWithoutActionsStillHasACategoryToReportItsDismissal() async throws {
        let module = module()
        let result = await module.call(PlatformCall(callId: "c", call: "notifications.post", args: [
            "id": .string("n"), "channel": .string("news"), "title": .string("Hello"),
        ]))
        XCTAssertEqual(result, .success(.object([:])))
        let category = try XCTUnwrap(client.requests.first?.categoryIdentifier)
        XCTAssertEqual(client.categories[category], [])
    }

    func testAPushThroughTheSystemCarriesItsDataToTheTap() {
        let info: [AnyHashable: Any] = ["prototypeId": "home", "prototypePushData": #"{"sender":"Ada"}"#]
        XCTAssertEqual(PrototypeHostPush.data(in: info), .object(["sender": .string("Ada")]))
        XCTAssertEqual(PrototypeHostPush.data(in: ["prototypePushData": "{"]), .object([:]))
        XCTAssertNil(PrototypeHostPush.data(in: ["recordId": "r"]))
    }
}

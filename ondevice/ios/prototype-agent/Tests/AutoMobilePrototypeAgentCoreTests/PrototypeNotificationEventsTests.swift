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

    func testANotificationWithoutActionsStillHasACategoryToReportItsDismissal() async throws {
        let module = module()
        let result = await module.call(PlatformCall(callId: "c", call: "notifications.post", args: [
            "id": .string("n"), "channel": .string("news"), "title": .string("Hello"),
        ]))
        XCTAssertEqual(result, .success(.object([:])))
        let category = try XCTUnwrap(client.requests.first?.categoryIdentifier)
        XCTAssertEqual(client.categories[category], [])
    }
}

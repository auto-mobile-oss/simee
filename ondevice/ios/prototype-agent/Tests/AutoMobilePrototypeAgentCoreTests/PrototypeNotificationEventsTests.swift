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

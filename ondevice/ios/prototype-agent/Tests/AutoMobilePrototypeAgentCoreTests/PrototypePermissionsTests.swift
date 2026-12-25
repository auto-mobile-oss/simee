@testable import AutoMobilePrototypeAgentCore
import XCTest

@MainActor
final class PrototypePermissionsTests: XCTestCase {
    private final class Notifications: PrototypeNotificationAuthorizationSource {
        var current = PrototypePermissionState.notDetermined
        let changes = AsyncStream<Void> { _ in }

        func status() async -> PrototypePermissionState { current }
        func request(provisional _: Bool) async -> PrototypePermissionOutcome {
            current = .granted
            return .status(current)
        }

        func stop() {}
    }

    /// Holds the first pass at the permission it reads before `notifications`.
    private final class Camera: PrototypePermissionAuthority {
        private var waiter: CheckedContinuation<PrototypePermissionState, Never>?
        private var reading: CheckedContinuation<Void, Never>?

        func status() async -> PrototypePermissionState {
            await withCheckedContinuation {
                waiter = $0
                reading?.resume()
                reading = nil
            }
        }

        func untilRead() async {
            if waiter == nil { await withCheckedContinuation { reading = $0 } }
        }

        func answer() { waiter?.resume(returning: .denied) }
        func request() async -> PrototypePermissionOutcome { .cancelled }
        func stop() {}
    }

    private struct Bundle: PrototypeBundleReader {
        func containsInfoPlistKey(_: String) -> Bool { true }
    }

    func testTheFirstPassReportsAPermissionThatChangedAfterItsBaseline() async {
        let notifications = Notifications()
        let camera = Camera()
        let module = PrototypePermissionsModule(
            source: notifications, authorities: ["camera": camera], bundle: Bundle()
        )
        var stream = module.events.makeAsyncIterator()
        await camera.untilRead()
        // A request sets the baseline and its answer while the first pass still waits for the camera.
        let result = await module.call(PlatformCall(
            callId: "p", call: "permissions.request", args: ["names": .array([.string("notifications")])]
        ))
        XCTAssertEqual(result, .success(.object(["results": .object(["notifications": .string("granted")])])))
        // Then Settings turns it off, and the pass reads it.
        notifications.current = .denied
        camera.answer()
        func changed(_ state: String) -> PlatformEvent {
            PlatformEvent(event: "permissions.changed", data: .object([
                "name": .string("notifications"), "state": .string(state),
            ]))
        }
        let refreshed = PlatformEvent.stateRefresh("permissions")
        // The notifications baseline, its answer, the camera's baseline, then the change in Settings.
        for expected in [refreshed, changed("granted"), refreshed, changed("denied")] {
            let event = await stream.next()
            XCTAssertEqual(event, expected)
        }
        XCTAssertEqual(module.state["notifications"], .string("denied"))
        module.stop()
    }
}

@testable import AutoMobilePrototypeAgentCore
import XCTest

/// Video belongs to the agent alone (#4078): an app that shows saved prototypes, as ProtoViewer does on
/// Android, takes its modules from `systemModules`, which has no player.
@MainActor
final class PrototypeMediaHostsTests: XCTestCase {
    private final class Quiet: PrototypeLinkOpener, PrototypeSettingsURLOpener, PrototypeConnectivitySource {
        var appSettingsURL: URL? { nil }
        var notificationSettingsURL: URL? { nil }
        func openExternally(_: URL) async -> Bool { false }
        func presentInApp(_: URL) -> Bool { false }
        func open(_: URL) async -> Bool { false }
        func start(_: @escaping @MainActor @Sendable (PrototypeConnectivityReading) -> Void) {}
        func stop() {}
    }

    func testAnAppThatShowsSavedPrototypesHasNoVideo() {
        let quiet = Quiet()
        let registry = PrototypePlatformRegistry.systemModules(
            clipboard: FakePrototypeClipboard(), connectivity: quiet, links: quiet, settings: quiet
        )
        XCTAssertNil(registry.modules["media"])
        XCTAssertEqual(registry.capabilities.filter { $0.contains("media") }, [])
    }
}

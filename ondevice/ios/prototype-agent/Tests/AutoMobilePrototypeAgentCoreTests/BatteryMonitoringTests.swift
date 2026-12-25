@testable import AutoMobilePrototypeAgentCore
import XCTest

@MainActor
final class BatteryMonitoringTests: XCTestCase {
    private final class Control: BatteryMonitoringControl {
        var isEnabled: Bool
        init(_ isEnabled: Bool) { self.isEnabled = isEnabled }
    }

    /// A device's battery source without UIKit: it holds monitoring while it runs.
    private final class Source: PrototypeDeviceStatusSource {
        let monitoring: BatteryMonitoringScope
        init(_ owner: BatteryMonitoringOwner) { monitoring = BatteryMonitoringScope(owner: owner) }

        func start(_ update: @escaping @MainActor @Sendable ([String: JSONValue]) -> Void) {
            monitoring.start()
            update(["state": .string("full")])
        }

        func stop() { monitoring.stop() }
    }

    func testStoppingTheModuleOfOneRegistryLeavesMonitoringOnForTheOther() {
        for prior in [false, true] {
            let control = Control(prior)
            let owner = BatteryMonitoringOwner(control: control)
            let embedded = PrototypeDeviceStatusModule.battery(source: Source(owner))
            let agent = PrototypeDeviceStatusModule.battery(source: Source(owner))
            _ = embedded.state
            XCTAssertTrue(control.isEnabled)
            _ = agent.state
            embedded.stop()
            XCTAssertTrue(control.isEnabled, "the agent still reads the battery")
            agent.stop()
            XCTAssertEqual(control.isEnabled, prior)
        }
    }

    func testRepeatedStartsAndStopsCountOnce() {
        let control = Control(false)
        let owner = BatteryMonitoringOwner(control: control)
        let first = BatteryMonitoringScope(owner: owner)
        let second = BatteryMonitoringScope(owner: owner)
        first.stop()
        XCTAssertFalse(control.isEnabled)
        first.start()
        first.start()
        second.start()
        first.stop()
        first.stop()
        XCTAssertTrue(control.isEnabled)
        second.stop()
        XCTAssertFalse(control.isEnabled)
        // A new first start saves the host's new setting.
        control.isEnabled = true
        first.start()
        first.stop()
        XCTAssertTrue(control.isEnabled)
    }
}

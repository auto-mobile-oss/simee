@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeCapabilitiesTests: XCTestCase {
    private func required(_ action: String) throws -> Set<String> {
        try PrototypeStrictCapabilities.required(decodeJSON("""
        {"id":"p","requires":{"platform":["notifications"],"permissions":[{"name":"notifications","purpose":"x"}]},
         "state":{"s":""},"root":{"type":"button","label":"Go","onTap":[\(action)]}}
        """).objectFields ?? [:])
    }

    func testANotificationReadInASetStateValueNeedsOnlyPermissions() throws {
        let authorization = try required(
            #"{"type":"setState","key":"s","value":{"platform":"/notifications/authorization"}}"#
        )
        XCTAssertTrue(authorization.contains("prototype_platform_permissions_v1"))
        XCTAssertFalse(authorization.contains("prototype_platform_notifications_v1"))
        // Any other read is the notifications module's.
        let badge = try required(#"{"type":"setState","key":"s","value":{"platform":"/notifications/badge"}}"#)
        XCTAssertTrue(badge.contains("prototype_platform_notifications_v1"))
        // A literal is no read.
        let literal = try required(#"{"type":"setState","key":"s","value":"/notifications/authorization"}"#)
        XCTAssertTrue(literal.contains("prototype_platform_notifications_v1"))
    }
}

@testable import AutoMobilePrototypeAgentCore
import Foundation
import XCTest

func decodeSpec(_ json: String) throws -> PrototypeSpec {
    try JSONDecoder().decode(PrototypeSpec.self, from: Data(json.utf8))
}

func decodeActions(_ json: String) throws -> [PrototypeAction] {
    try JSONDecoder().decode([PrototypeAction].self, from: Data(json.utf8))
}

func decodeJSON(_ json: String) throws -> JSONValue {
    try JSONDecoder().decode(JSONValue.self, from: Data(json.utf8))
}

/// Every node of `type` below `node`, in tree order.
func nodes(_ type: String, in node: PrototypeNode) -> [PrototypeNode] {
    (node.type == type ? [node] : []) + ((node.children ?? []) + [node.child].compactMap { $0 })
        .flatMap { nodes(type, in: $0) }
}

/// Fires every live timer when told to.
final class ManualClock: PrototypeClock {
    final class Timer: PrototypeTimerHandle {
        var fire: (() -> Void)?
        init(_ fire: @escaping () -> Void) { self.fire = fire }
        func cancel() { fire = nil }
    }

    private var timers: [Timer] = []

    func schedule(afterMilliseconds _: Int, _ fire: @escaping () -> Void) -> any PrototypeTimerHandle {
        let timer = Timer(fire)
        timers.append(timer)
        return timer
    }
}

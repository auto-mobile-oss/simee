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

/// Wall time and timers that only `advance` moves.
final class SteppedClock: PrototypeClock {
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
            timers.removeAll { $0.fire == nil }
            fire?()
        }
        nowMilliseconds = end
        timers.removeAll { $0.fire == nil }
    }
}

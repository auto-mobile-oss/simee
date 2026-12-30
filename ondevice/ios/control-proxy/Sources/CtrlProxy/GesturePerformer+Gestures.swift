import Foundation
import ObjCExceptionCatcher
import os
#if os(iOS)
    import UIKit
#endif
#if canImport(XCTest) && os(iOS)
    import XCTest
#endif

extension GesturePerformer {
    nonisolated static func consumerUsage(for button: String) throws -> UInt32 {
        switch button {
        case "volume_up": return 0xE9
        case "volume_down": return 0xEA
        case "power": return 0x30
        default: throw GestureError.notSupported("Consumer button: \(button)")
        }
    }

    /// HID keyboard-page (0x07) usages for a letter shortcut chord, modifiers first and the
    /// letter last, or nil when the key is not a letter or has no modifiers (#18908).
    nonisolated static func letterChordUsages(key: String, modifiers: [String]) throws -> [UInt32]? {
        let scalars = Array(key.lowercased().unicodeScalars)
        guard scalars.count == 1, let letter = scalars.first, ("a" ... "z").contains(letter),
              !modifiers.isEmpty
        else { return nil }
        let letterA = Unicode.Scalar("a").value
        return try hidModifierUsages(modifiers) + [0x04 + letter.value - letterA]
    }

    /// HID keyboard-page usages for modifiers, in the order given, each once.
    private nonisolated static func hidModifierUsages(_ modifiers: [String]) throws -> [UInt32] {
        var usages: [UInt32] = []
        for modifier in modifiers.map({ $0.lowercased() }) {
            let usage: UInt32
            switch modifier {
            case "ctrl": usage = 0xE0
            case "shift": usage = 0xE1
            case "alt": usage = 0xE2
            case "meta": usage = 0xE3
            default: throw GestureError.notSupported("Keyboard modifier: \(modifier)")
            }
            if !usages.contains(usage) { usages.append(usage) }
        }
        return usages
    }

    /// HID keyboard-page usages for a key the simulator sends as its hardware keyboard, so it needs
    /// no focused field: a letter shortcut chord (#18908), or Escape with any modifiers (#4104).
    nonisolated static func hidKeyUsages(key: String, modifiers: [String]) throws -> [UInt32]? {
        if let chord = try letterChordUsages(key: key, modifiers: modifiers) { return chord }
        guard key.lowercased() == "escape" else { return nil }
        return try hidModifierUsages(modifiers) + [escapeUsage]
    }

    nonisolated static let escapeUsage: UInt32 = 0x29

    /// Presses `usages` down in order, then up in reverse, with `pause` between events. A key that
    /// went down always comes up: when an event fails or a pause is cancelled mid-chord, the keys
    /// still held are released at once, last pressed first, before the error is rethrown, so a
    /// failed shortcut never leaves Cmd held for every later key press (#4104).
    static func pressHIDChord(
        usages: [UInt32], pause: () async throws -> Void, post: (_ usage: UInt32, _ down: Bool) throws -> Void
    )
        async throws
    {
        var held: [UInt32] = []
        do {
            for usage in usages {
                if !held.isEmpty { try await pause() }
                try post(usage, true)
                held.append(usage)
            }
            while let usage = held.last {
                try await pause()
                try post(usage, false)
                held.removeLast()
            }
        } catch {
            for usage in held.reversed() {
                try? post(usage, false)
            }
            throw error
        }
    }

    /// Cmd+H: the one letter chord whose effect (the home screen) the runner can verify.
    nonisolated static func isHomeChord(_ usages: [UInt32]) -> Bool {
        usages == [0xE3, 0x0B]
    }

    nonisolated static let homeChordNotDeliveredMessage =
        "Key 'h' with meta was not delivered: the home screen did not appear after Cmd+H. "
            + "This simulator accepts the chord without acting on it (seen on iPhone Duo); "
            + "use pressButton home or homeScreen instead"

    nonisolated static func swipeVelocity(distance: Double, duration: TimeInterval) -> Double? {
        guard distance.isFinite, duration.isFinite, distance > 0, duration > 0 else { return nil }
        return min(max(distance / duration, 100), 10000)
    }

    nonisolated static func longPressDuration(_ milliseconds: Int?) -> TimeInterval {
        TimeInterval(milliseconds ?? 1000) / 1000.0
    }
}

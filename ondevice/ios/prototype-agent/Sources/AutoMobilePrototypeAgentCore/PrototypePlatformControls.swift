import Foundation

extension PrototypeTheme {
    /// Whether the simple inputs (switch, checkbox, radio group, segmented button, select), the bars, dialogs and menus follow iOS
    /// rather than the Material drawing. Only an authored `design: platform` asks for it: a spec
    /// without a design keeps the look it had (#4074).
    var drawsPlatformInputs: Bool { design == .platform }
}

/// What a system segmented control needs beyond UIKit's own state: which segment a point is in and
/// where each one lies, so every option keeps an accessibility element with its own identifier.
struct PrototypeSegments: Equatable, Sendable {
    let count: Int
    let size: CGSize
    let rightToLeft: Bool

    /// The option at `x`, nil outside the control.
    func index(at x: Double) -> Int? {
        guard count > 0, size.width > 0, x >= 0, x < size.width else { return nil }
        let place = Swift.min(Int(x / (size.width / Double(count))), count - 1)
        return rightToLeft ? count - 1 - place : place
    }

    /// The part of the control the option at `index` takes; segments share the width evenly.
    func frame(_ index: Int) -> CGRect {
        guard count > 0, (0 ..< count).contains(index) else { return .zero }
        let width = size.width / Double(count)
        let place = rightToLeft ? count - 1 - index : index
        return CGRect(x: width * Double(place), y: 0, width: width, height: size.height)
    }

    /// UIKit reports only a changed segment, while a tap on the selected option runs the node's
    /// `onTap` too. The option such a tap chose again: the one it landed on, when that was already
    /// selected as the touch began. Nil when UIKit reports the tap itself.
    func reselected(at x: Double, selectedAtTouchDown: Int?) -> Int? {
        guard let landed = index(at: x), landed == selectedAtTouchDown else { return nil }
        return landed
    }
}

extension PrototypeNode {
    /// Whether the system's navigation bar draws the title large: as `ios.navigationTitle` says, or for
    /// the two variants with a title row of its own.
    var largeNavigationTitle: Bool {
        ios?.navigationTitle.map { $0 == "large" } ?? ["medium", "large"].contains(variant ?? "")
    }

    /// The option the bound key holds, nil when it names none.
    func selectedOption(state: [String: JSONValue]) -> Int? {
        guard let value = stateKey.flatMap({ state[$0]?.stringValue }) else { return nil }
        return options?.firstIndex { $0.value == value }
    }

    /// A menu's entries between its dividers, each with its index among all items, which is its test id.
    var menuSections: [[(index: Int, entry: PrototypeMenuEntry)]] {
        var sections: [[(index: Int, entry: PrototypeMenuEntry)]] = [[]]
        for (index, item) in (menuItems ?? []).enumerated() {
            if let entry = item.entry { sections[sections.count - 1].append((index, entry)) } else { sections.append([]) }
        }
        return sections.filter { !$0.isEmpty }
    }

    /// The item `ios.tab.role: search` on the bar sets apart: the last one, where iOS puts its search tab.
    var searchTab: Int? {
        guard ios?.tab?.role == "search", let count = items?.count, count > 1 else { return nil }
        return count - 1
    }
}

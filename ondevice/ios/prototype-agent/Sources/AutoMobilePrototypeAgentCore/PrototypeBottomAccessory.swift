import Foundation

/// `ios.bottomAccessory`: the view iOS shows above a tab bar (#4074). A bar's accessory is authored
/// inside its `ios` block, where nothing after the contract walk looks for nodes, so the checks and
/// the renderer read a tree that has it as the bar's `child`, a slot the contract gives no bar. On any
/// other node an accessory is never drawn, and stays where it is. `sim-prototype`'s `accessory.rs` is
/// the twin.
struct PrototypeBottomAccessory {
    private static let slot = ".child"
    private static let authoredSlot = ".ios.bottomAccessory"

    /// The bars with an accessory, by their paths in the placed tree, outer ones first.
    private var hosts: [String] = []

    /// The accessory of a bar iOS draws one above.
    static func drawn(_ fields: [String: JSONValue]) -> JSONValue? {
        guard ["tabBar", "bottomNav"].contains(fields["type"]?.stringValue),
              let accessory = fields["ios"]?.objectFields?["bottomAccessory"], accessory.objectFields != nil
        else { return nil }
        return accessory
    }

    /// `root` with its accessories placed, and where they are.
    static func placed(_ root: JSONValue) -> (root: JSONValue, accessories: PrototypeBottomAccessory) {
        var accessories = PrototypeBottomAccessory()
        return (accessories.place(root, path: "root"), accessories)
    }

    /// `spec` with the accessories of its root placed.
    static func placed(spec: [String: JSONValue]) -> [String: JSONValue] {
        guard let root = spec["root"] else { return spec }
        var spec = spec
        spec["root"] = placed(root).root
        return spec
    }

    private mutating func place(_ node: JSONValue, path: String) -> JSONValue {
        guard case var .object(fields) = node else { return node }
        if let accessory = Self.drawn(fields), var ios = fields["ios"]?.objectFields {
            ios["bottomAccessory"] = nil
            fields["ios"] = .object(ios)
            fields["child"] = accessory
            hosts.append(path)
        }
        let slots = fields["type"] == .string("adaptive") ? PrototypeAdaptive.slots : ["child", "header", "footer"]
        for name in slots {
            if let child = fields[name] { fields[name] = place(child, path: "\(path).\(name)") }
        }
        if case let .array(children)? = fields["children"] {
            fields["children"] = .array(children.enumerated().map {
                place($0.element, path: "\(path).children[\($0.offset)]")
            })
        }
        if let screens = fields["screens"]?.objectFields {
            var placed: [String: JSONValue] = [:]
            for (name, screen) in screens {
                placed[name] = place(screen, path: PrototypeStacks.screenPath(path, name: name))
            }
            fields["screens"] = .object(placed)
        }
        return .object(fields)
    }

    /// `entry` with the path it has in the placed tree.
    func located(_ entry: PrototypeLocatedValue) -> PrototypeLocatedValue {
        for host in hosts.reversed() {
            if let rest = Self.rest(of: entry.path, under: authored(host) + Self.authoredSlot) {
                var moved = PrototypeLocatedValue(value: entry.value, path: host + Self.slot + rest)
                moved.operandTemplated = entry.operandTemplated
                moved.repeatItem = entry.repeatItem
                return moved
            }
        }
        return entry
    }

    /// `path`, a path in the placed tree, as its author wrote it.
    func authored(_ path: String) -> String {
        // Inner bars first: an outer bar's path is a prefix of theirs and is still unchanged.
        hosts.reversed().reduce(path) { path, host in
            Self.rest(of: path, under: host + Self.slot).map { host + Self.authoredSlot + $0 } ?? path
        }
    }

    private static func rest(of path: String, under prefix: String) -> String? {
        guard path.hasPrefix(prefix) else { return nil }
        let rest = path.dropFirst(prefix.count)
        return rest.isEmpty || rest.hasPrefix(".") || rest.hasPrefix("[") ? String(rest) : nil
    }
}

import Foundation

/// Material 3 Expressive node vocabulary (#15258), shared by strict and bundle capability collection.
enum PrototypeM3Expressive {
    static let capability = "prototype_m3_expressive_v1"
    static func required(_ node: [String: JSONValue]) -> Bool {
        switch node["type"]?.stringValue {
        case "loadingIndicator": true
        case "segmentedButton": node["variant"]?.stringValue == "connected"
        case "progress": node["variant"]?.stringValue == "wavy"
        case "button": node["split"]?.objectFields != nil
        case "fab": node["menu"]?.objectFields != nil
        default: false
        }
    }

    /// The menus inside a node, each with the field that holds its entries: a split button's and a
    /// floating button's.
    static let menus = [("split", "menu"), ("menu", "items")]

    static func mapMenus(_ fields: inout [String: JSONValue], _ map: (inout [String: JSONValue]) -> Void) {
        guard ["button", "fab"].contains(fields["type"]?.stringValue) else { return }
        for (key, items) in menus {
            guard var menu = fields[key]?.objectFields, case let .array(entries)? = menu[items] else { continue }
            menu[items] = .array(entries.map { entry in
                guard var own = entry.objectFields else { return entry }
                map(&own)
                return .object(own)
            })
            fields[key] = .object(menu)
        }
    }

    // MARK: Shapes

    /// How far the loading indicator's lobes stand out at `loop` (0 to 1): they swell twice a turn.
    static func lobeDepth(loop: Double) -> Double { 0.08 + 0.06 * cos(4 * .pi * loop) }

    /// A closed outline of rounded lobes: the radius follows a cosine of relative `depth`.
    static func lobes(_ count: Int, radius: Double, depth: Double, center: CGPoint) -> [CGPoint] {
        (0 ..< 96).map { step in
            let angle = 2 * Double.pi * Double(step) / 96
            let reach = radius * (1 - depth) + radius * depth * cos(Double(count) * angle)
            return CGPoint(x: center.x + reach * cos(angle), y: center.y + reach * sin(angle))
        }
    }

    /// The drawn part of a wavy track, from 0 to 1: up to `fraction` when bound, else a stretch that
    /// slides through with `phase`, resting at 0.3 without motion.
    static func waveSpan(fraction: Double?, phase: Double?) -> (start: Double, end: Double) {
        if let fraction { return (0, min(max(fraction, 0), 1)) }
        guard let phase else { return (0, 0.3) }
        return (min(max(phase * 1.3 - 0.3, 0), 1), min(max(phase * 1.3, 0), 1))
    }

    /// A sine line between two x positions; `phase` is a part of one wavelength.
    static func wave(
        from start: Double, to end: Double, middle: Double, amplitude: Double, length: Double, phase: Double
    )
        -> [CGPoint]
    {
        stride(from: start, through: end, by: 2).map { x in
            CGPoint(x: x, y: middle + amplitude * sin(2 * .pi * (x / length - phase)))
        }
    }
}

/// `button.split`: the entries its second half opens.
struct PrototypeButtonSplit: Decodable {
    let menu: [PrototypeMenuItem]
}

/// `fab.menu`: the buttons it opens above itself.
struct PrototypeFabMenu: Decodable {
    let items: [PrototypeAppBarAction]
}

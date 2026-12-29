/// Detents retain author order; fixed points never exceed the container height.
func prototypeSheetHeights(detents: [Detent], containerHeight: Double) -> [Double] {
    detents.map { $0.height(in: containerHeight) }
}

/// Positive drag is downward. Snapping ties retain author order, as on Android.
/// Empty detents leave the sheet unchanged; the renderer disables dragging in that case.
func settlePrototypeSheet(heights: [Double], current: Double, drag: Double, dismissOnSwipe: Bool) -> Double? {
    guard let smallest = heights.min() else { return current }
    let desired = current - drag
    if dismissOnSwipe, desired < smallest / 2 { return nil }
    return heights.min { abs($0 - desired) < abs($1 - desired) }
}

/// How far iOS keeps a sheet from the sides and the bottom: since iOS 26 one below its full height
/// `floats`; at full height, and before, it reaches the edges.
func prototypePlatformSheetInset(height: Double?, container: Double, floats: Bool) -> Double {
    guard floats, let height, height < container else { return 0 }
    return 8
}

/// Where iPadOS puts a sheet that doesn't reach the window's edges, as measured on iOS 27.2.
struct PrototypePlatformSheetCard: Equatable {
    /// nil: as wide as its content.
    var width: Double?
    /// Its full height, which the detents are part of; the most a card as tall as its content gets.
    var height: Double
    /// From the window's bottom to the card's, at every detent.
    var bottom: Double

    /// nil: the sheet spans the window and stands on its bottom edge, as it always does on an iPhone.
    /// Without a `sizing` a sheet is a `form`.
    init?(sizing: String?, regularWidth: Bool, detents: Int, window: (width: Double, height: Double)) {
        guard regularWidth else { return nil }
        let margin = 32.0
        let most = max(window.height - 2 * margin, 0)
        switch sizing {
        case "fitted":
            (width, height, bottom) = (nil, most, margin)
            return
        case "page":
            guard window.width > 928 else { return nil }
            (width, height) = (928, most)
        default:
            (width, height) = (min(580, window.width), min(660, most))
        }
        bottom = (window.height - height) / 2
        // One that can be dragged between heights has the window's whole height for it.
        if detents > 1 { (height, bottom) = (max(window.height - margin - 20, 0), 20) }
    }
}

/// A card under a finger: it grows and shrinks between its detents, and below the lowest it moves down
/// as it is.
func prototypePlatformSheetCardDrag(heights: [Double], current: Double, drag: Double)
    -> (height: Double, offset: Double)
{
    guard let lowest = heights.min(), let highest = heights.max() else { return (current, max(drag, 0)) }
    let wanted = current - drag
    return (min(max(wanted, lowest), highest), max(lowest - wanted, 0))
}

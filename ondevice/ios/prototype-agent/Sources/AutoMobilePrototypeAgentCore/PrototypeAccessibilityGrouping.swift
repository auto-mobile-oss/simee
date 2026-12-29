enum AccessibilityGrouping: Equatable, Sendable {
    case leaf
    case contain
    case combine
}

/// Composite containers preserve each child's identifier; tappable layouts become one element.
func prototypeAccessibilityGrouping(type: String, tappable: Bool, opensMenu: Bool = false) -> AccessibilityGrouping {
    // A split button and a floating button with a menu are several buttons.
    if type == "list" || opensMenu { return .contain }
    if [
        "radioGroup", "segmentedButton", "select", "menu", "contextMenu", "popover", "topAppBar", "tabBar",
        "bottomNav", "searchBar",
        "dialog", "snackbar",
        "bottomSheet", "drawer", "map", "webView", "videoPlayer", "adaptive",
    ].contains(type) {
        return .contain
    }
    guard ["box", "row", "column", "flow", "grid", "carousel", "scroll", "pager", "stack", "card"].contains(type)
    else { return .leaf }
    return tappable ? .combine : .contain
}

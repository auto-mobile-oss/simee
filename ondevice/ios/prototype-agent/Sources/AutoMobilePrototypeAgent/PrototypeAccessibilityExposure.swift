#if canImport(UIKit)
    import SwiftUI

    extension View {
        /// Takes a kept but covered or closed subtree out of the accessibility tree, and puts it back,
        /// without changing its identity: scroll offsets and view state survive.
        ///
        /// SwiftUI makes no nodes, UIKit's fields included, where `accessibilityEnabled` is false. The tree
        /// XCUITest and simee read lists the nodes under `accessibilityHidden(true)` all the same (#4052),
        /// so a covered button took the press meant for the screen above it. And any accessibility
        /// modifier here, `accessibilityHidden(false)` too, gives a control that is alone in the subtree the
        /// whole subtree's box.
        func prototypeAccessibilityHidden(_ hidden: Bool) -> some View {
            transformEnvironment(\.accessibilityEnabled) { if hidden { $0 = false } }
        }

        /// `accessibilityAddTraits`, and nothing at all for no traits: SwiftUI merges a container that has the
        /// modifier with the one control in it, which then has the container's box, and a tap at its middle
        /// lands beside it (a button after a spacer, #4052).
        @ViewBuilder
        func prototypeAccessibilityTraits(_ traits: AccessibilityTraits) -> some View {
            if traits.isEmpty { self } else { accessibilityAddTraits(traits) }
        }
    }
#endif

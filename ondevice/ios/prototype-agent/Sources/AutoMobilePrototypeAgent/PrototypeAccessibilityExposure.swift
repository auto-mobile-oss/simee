#if canImport(UIKit)
    import SwiftUI

    extension View {
        /// Takes a kept but covered or closed subtree out of the accessibility tree, and puts it back,
        /// without changing its identity: scroll offsets and view state survive.
        ///
        /// VoiceOver honours `accessibilityHidden`, but the tree XCUITest and simee read lists the
        /// nodes under it all the same (#4052), so a covered button takes the press meant for the
        /// screen above it. SwiftUI makes no nodes at all where `accessibilityEnabled` is false.
        func prototypeAccessibilityHidden(_ hidden: Bool) -> some View {
            transformEnvironment(\.accessibilityEnabled) { if hidden { $0 = false } }
                .accessibilityHidden(hidden)
        }
    }
#endif

import os
import SwiftUI

/// A page that fits a foldable's screen, or breaks as it folds, for `fold_stress` (simee#6421).
/// `automobile://playground/demos/fold?mode=good` opens it.
struct FoldDemo: View {
    enum Mode: String {
        case good
        /// Ends when the screens swap twice in a moment.
        case crash
        /// Keeps the size of the screen it was opened on.
        case stale
    }

    /// An iPhone Duo's swap takes 1 to 2 s itself, so a fold turned around is no quicker than this.
    private static let turned: Duration = .milliseconds(2500)
    private static let log = Logger(subsystem: "dev.jasonpearson.automobile.Playground", category: "fold")

    let mode: Mode
    @State private var first: CGSize?
    @State private var swappedAt: ContinuousClock.Instant?

    var body: some View {
        GeometryReader { screen in
            let size = mode == .stale ? first ?? screen.size : screen.size
            ZStack(alignment: .bottomTrailing) {
                // SwiftUI says a container is as large as what is in it: this is as large as the page.
                Color.clear
                    .accessibilityElement()
                    .accessibilityLabel("Page")
                    .accessibilityIdentifier("fold_page")
                Text("Mode: \(mode.rawValue)")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                Button("Corner") {}
                    .padding(40)
                    .accessibilityIdentifier("fold_corner")
            }
            .frame(width: size.width, height: size.height)
            .onAppear { first = first ?? screen.size }
            .onChange(of: screen.size) { _, _ in
                let now = ContinuousClock.now
                let since = swappedAt.map { "\(now - $0)" } ?? "the start"
                Self.log.notice("swapped \(since, privacy: .public) after the last swap")
                if mode == .crash, let swappedAt, now - swappedAt < Self.turned {
                    fatalError("the fold was turned around")
                }
                swappedAt = now
            }
        }
        .ignoresSafeArea()
    }
}

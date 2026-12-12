import SwiftUI

// A host with no behavior: the build's first artifact (#2453), replaced as targets are added.
@main
struct PlaceholderApp: App {
  var body: some Scene {
    WindowGroup { Color.clear }
  }
}
